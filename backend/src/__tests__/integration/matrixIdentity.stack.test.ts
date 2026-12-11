// public.matrix_accounts on a real Postgres (npm run test:stack): the unique
// keys and compare-and-set writes that make provisioning race-safe, the
// identity-column trigger, the format check, the deny-all grants, and the
// account-deletion order (20261211_02): an auth user cannot be deleted while
// their chat account is open, and a closed row stays as a tombstone. Also
// the `amr` claim a real GoTrue sign-in carries, which the recent-sign-in
// check reads. The homeserver is the in-memory fake; the database and
// GoTrue are real.
import { randomUUID } from "node:crypto";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { asRole, stackAuth, stackConfigured, stackDb, stackUserAuth } from "./stackDb";
import { closeMatrixAccountsForUser } from "../../modules/matrix-identity/matrixIdentity.deactivate";
import { lastAuthenticatedAt } from "../../middleware/recentSignIn";
import type { MatrixIdentityConfig } from "../../lib/matrixIdentityConfig";
import { generateKeyPairSync } from "node:crypto";
import { ensureAccount } from "../../modules/matrix-identity/matrixIdentity.provision";
import { dbAccountStore } from "../../modules/matrix-identity/matrixIdentity.store";
import { fakeHomeserver } from "../../modules/matrix-identity/__tests__/fakes";

const maybeDescribe = stackConfigured ? describe : describe.skip;
const db = stackDb()!;
const SERVER = `home-${randomUUID().slice(0, 8)}.test`;
const users: string[] = [];
const emails = new Map<string, string>();

async function newUser(): Promise<string> {
  const email = `matrix-${randomUUID()}@example.com`;
  const created = await stackAuth().admin.createUser({
    email,
    password: "StackTest1!",
    email_confirm: true,
  });
  if (created.error || !created.data.user) throw created.error ?? new Error("could not create a user");
  users.push(created.data.user.id);
  emails.set(created.data.user.id, email);
  return created.data.user.id;
}

/** Close every open row of these users directly, so the users can be deleted afterwards. */
async function closeDirectly(ids: string[]) {
  for (const id of ids) {
    await db
      .from("matrix_accounts")
      .update({ state: "deactivated", deactivated_at: new Date().toISOString(), reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null })
      .eq("owner_user_id", id)
      .neq("state", "deactivated");
  }
}

const config = (): MatrixIdentityConfig => ({
  serverName: SERVER,
  homeserverUrl: "http://127.0.0.1:1",
  homeserverPublicUrl: "https://matrix.example.test",
  registrationSharedSecret: "s".repeat(40),
  adminAccessToken: "admin",
  loginSigningKey: generateKeyPairSync("ec", { namedCurve: "prime256v1" }).privateKey,
  loginIssuer: "chat-identity/stack",
  identityReset: "allowed",
  reauthEncryptionSecret: "e".repeat(40),
  requestTimeoutMs: 1_000,
});

maybeDescribe("matrix_accounts on Postgres", () => {
  let owner = "";
  let other = "";
  beforeAll(async () => {
    owner = await newUser();
    other = await newUser();
  });
  afterAll(async () => {
    await closeDirectly(users);
    for (const id of users) await stackAuth().admin.deleteUser(id);
  });

  it("concurrent first calls end with exactly one row and one registration", async () => {
    const hs = fakeHomeserver(SERVER);
    const deps = {
      store: dbAccountStore(db),
      homeserver: hs.homeserver,
      serverName: SERVER,
      identityReset: "allowed" as const,
      reauthEncryptionSecret: "e".repeat(40),
      leaseMs: 30_000,
      waitMs: 10_000,
      log: () => undefined,
    };
    const results = await Promise.all(Array.from({ length: 8 }, () => ensureAccount(deps, owner)));
    const rows = await db.from("matrix_accounts").select("*").eq("owner_user_id", owner);
    expect(rows.error).toBeNull();
    expect(rows.data).toHaveLength(1);
    expect(rows.data![0]).toMatchObject({ state: "active", server_name: SERVER });
    expect(rows.data![0].reauth_secret_ciphertext).toEqual(expect.any(String));
    expect(hs.count("registerUser")).toBe(1);
    for (const result of results) {
      if (result.ok) expect(result.data.id).toBe(rows.data![0].id);
      else expect(result.failure.kind).toBe("busy");
    }
  });

  it("admits one person row per person per home, and one row per localpart per home", async () => {
    const store = dbAccountStore(db);
    const localpart = "pqqqqqqqqqqqqqqqqqqqq";
    const first = await store.insertProvisioning({ id: randomUUID(), ownerUserId: other, serverName: SERVER, localpart, sealed: null });
    expect(first.ok && first.data !== "duplicate").toBe(true);
    const sameOwner = await store.insertProvisioning({
      id: randomUUID(),
      ownerUserId: other,
      serverName: SERVER,
      localpart: "prrrrrrrrrrrrrrrrrrrr",
      sealed: null,
    });
    expect(sameOwner).toEqual({ ok: true, data: "duplicate" });
    const sameLocalpart = await store.insertProvisioning({
      id: randomUUID(),
      ownerUserId: owner,
      serverName: `x${SERVER}`,
      localpart,
      sealed: null,
    });
    expect(sameLocalpart.ok && sameLocalpart.data !== "duplicate").toBe(true);
    const clash = await store.insertProvisioning({
      id: randomUUID(),
      ownerUserId: await newUser(),
      serverName: SERVER,
      localpart,
      sealed: null,
    });
    expect(clash).toEqual({ ok: true, data: "duplicate" });
  });

  it("lets exactly one of two concurrent claims take the lease, and honours an unexpired one", async () => {
    const store = dbAccountStore(db);
    const user = await newUser();
    const inserted = await store.insertProvisioning({
      id: randomUUID(),
      ownerUserId: user,
      serverName: SERVER,
      localpart: `p${"s".repeat(20)}`,
      sealed: null,
    });
    if (!inserted.ok || inserted.data === "duplicate") throw new Error("insert failed");
    const row = inserted.data;
    const now = new Date();
    const later = new Date(now.getTime() + 30_000);
    const [a, b] = await Promise.all([store.claimLease(row, now, later), store.claimLease(row, now, later)]);
    const winners = [a, b].filter((r) => r.ok && r.data);
    expect(winners).toHaveLength(1);
    const held = winners[0].ok ? winners[0].data! : row;
    expect(held.provisioning_attempts).toBe(1);
    // An unexpired lease blocks even a caller that read the new counter.
    expect(await store.claimLease(held, new Date(now.getTime() + 1_000), later)).toEqual({ ok: true, data: null });
    // After it expires, the next attempt takes it.
    const expired = await store.claimLease(held, new Date(later.getTime() + 1), new Date(later.getTime() + 30_000));
    expect(expired.ok && expired.data?.provisioning_attempts).toBe(2);
    // A writer holding the stale counter can no longer activate.
    expect(await store.markActive(row.id, 1, false, new Date())).toEqual({ ok: true, data: null });
    const active = await store.markActive(row.id, 2, true, new Date());
    expect(active.ok && active.data?.state).toBe("active");
    expect(await store.markConflict(row.id, 2, new Date())).toEqual({ ok: true, data: null });
  });

  it("never lets a row's owner, home, kind or localpart change", async () => {
    const [row] = (await db.from("matrix_accounts").select("id").eq("owner_user_id", owner)).data!;
    for (const patch of [
      { localpart: "pzzzzzzzzzzzzzzzzzzzz" },
      { owner_user_id: other },
      { server_name: "elsewhere.test" },
    ]) {
      const result = await db.from("matrix_accounts").update(patch).eq("id", row.id);
      expect(result.error?.code).toBe("23514");
    }
  });

  it("refuses a localpart outside the person format", async () => {
    for (const localpart of ["admin", "Pabcdefghijklmnopqrst", "pabcdefghijklmnopqrs1", "pabc"]) {
      const result = await db
        .from("matrix_accounts")
        .insert({ owner_user_id: await newUser(), server_name: SERVER, localpart });
      expect(result.error?.code).toBe("23514");
    }
  });

  it("is invisible and unwritable to anon and authenticated", async () => {
    const [row] = (await db.from("matrix_accounts").select("id").eq("owner_user_id", owner)).data!;
    for (const [role, caller] of [
      ["anon", null],
      ["authenticated", owner],
    ] as const) {
      expect((await asRole(role, caller, "select * from public.matrix_accounts where id = $1", [row.id])).code).toBe("42501");
      expect(
        (await asRole(role, caller, "update public.matrix_accounts set state = 'active' where id = $1", [row.id])).code,
      ).toBe("42501");
    }
  });

  async function activeUser(reset: "allowed" | "off" = "allowed") {
    const user = await newUser();
    const hs = fakeHomeserver(SERVER);
    const result = await ensureAccount(
      {
        store: dbAccountStore(db),
        homeserver: hs.homeserver,
        serverName: SERVER,
        identityReset: reset,
        reauthEncryptionSecret: reset === "allowed" ? "e".repeat(40) : null,
        leaseMs: 30_000,
      },
      user,
    );
    if (!result.ok) throw new Error("provisioning failed");
    return { user, hs, row: result.data };
  }

  it("refuses to delete an auth user while their chat account is open, in every open state", async () => {
    for (const state of ["active", "provisioning", "conflict", "deactivating"]) {
      const { user, row } = await activeUser();
      if (state !== "active") {
        const forced = await db.from("matrix_accounts").update({ state }).eq("id", row.id);
        expect(forced.error, state).toBeNull();
      }
      const deleted = await stackAuth().admin.deleteUser(user);
      expect(deleted.error, state).not.toBeNull();
      const still = await db.from("matrix_accounts").select("owner_user_id, state").eq("id", row.id).single();
      expect(still.data, state).toEqual({ owner_user_id: user, state });
      expect((await stackAuth().admin.getUserById(user)).data.user?.id, state).toBe(user);
    }
  });

  it("closes through the bridge, then lets the auth user go and keeps a tombstone with nothing personal", async () => {
    const { user, hs, row } = await activeUser();
    const closed = await closeMatrixAccountsForUser(db, user, { config: config(), homeserver: hs.homeserver, log: () => undefined });
    expect(closed).toEqual({ ok: true, data: { closed: 1, alreadyClosed: 0 } });
    expect(hs.accounts.get(`@${row.localpart}:${SERVER}`)).toMatchObject({ deactivated: true, devices: [] });
    const deleted = await stackAuth().admin.deleteUser(user);
    expect(deleted.error).toBeNull();
    const tomb = await db.from("matrix_accounts").select("*").eq("id", row.id).single();
    expect(tomb.data).toMatchObject({
      owner_user_id: null,
      server_name: SERVER,
      localpart: row.localpart,
      state: "deactivated",
      reauth_secret_ciphertext: null,
      reauth_secret_iv: null,
      reauth_secret_tag: null,
    });
    expect(tomb.data!.deactivated_at).toEqual(expect.any(String));
    // The localpart stays reserved: nobody else's row can take it.
    const reuse = await dbAccountStore(db).insertProvisioning({
      id: randomUUID(),
      ownerUserId: await newUser(),
      serverName: SERVER,
      localpart: row.localpart,
      sealed: null,
    });
    expect(reuse).toEqual({ ok: true, data: "duplicate" });
    // The tombstone cannot be deleted, given an owner, or reopened.
    expect((await db.from("matrix_accounts").delete().eq("id", row.id)).error?.code).toBe("23514");
    expect((await db.from("matrix_accounts").update({ owner_user_id: owner }).eq("id", row.id)).error?.code).toBe("23514");
    expect((await db.from("matrix_accounts").update({ state: "active" }).eq("id", row.id)).error?.code).toBe("23514");
  });

  it("only clears an owner on a closed row, and a closed row holds no secret", async () => {
    const { row } = await activeUser();
    // Not even the service role can detach an open row from its owner.
    expect((await db.from("matrix_accounts").update({ owner_user_id: null }).eq("id", row.id)).error?.code).toBe("23514");
    // Closed with the secret still on it: the owner cannot be cleared.
    await db.from("matrix_accounts").update({ state: "deactivated", deactivated_at: new Date().toISOString() }).eq("id", row.id);
    expect((await db.from("matrix_accounts").update({ owner_user_id: null }).eq("id", row.id)).error?.code).toBe("23514");
    // A closed row needs its time.
    const { row: other } = await activeUser();
    expect((await db.from("matrix_accounts").update({ state: "deactivated" }).eq("id", other.id)).error?.code).toBe("23514");
  });

  it("never deletes an active or closing row, and still lets an operator delete a provisioning or conflict row", async () => {
    const { row } = await activeUser();
    expect((await db.from("matrix_accounts").delete().eq("id", row.id)).error?.code).toBe("23514");
    await db.from("matrix_accounts").update({ state: "deactivating" }).eq("id", row.id);
    expect((await db.from("matrix_accounts").delete().eq("id", row.id)).error?.code).toBe("23514");
    expect((await db.from("matrix_accounts").update({ state: "active" }).eq("id", row.id)).error?.code).toBe("23514");
    for (const state of ["provisioning", "conflict"]) {
      const { row: open } = await activeUser();
      await db.from("matrix_accounts").update({ state }).eq("id", open.id);
      expect((await db.from("matrix_accounts").delete().eq("id", open.id)).error, state).toBeNull();
    }
  });

  it("starts deactivation only by compare-and-set, and a provisioning row only once its lease is free", async () => {
    const store = dbAccountStore(db);
    const { row } = await activeUser();
    const [a, b] = await Promise.all([store.beginDeactivation(row, new Date()), store.beginDeactivation(row, new Date())]);
    expect([a, b].filter((r) => r.ok && r.data)).toHaveLength(1);
    const closed = await store.markDeactivated(row.id, new Date());
    expect(closed.ok && closed.data).toMatchObject({ state: "deactivated", reauth_secret_ciphertext: null });
    expect(await store.markDeactivated(row.id, new Date())).toEqual({ ok: true, data: null });

    const user = await newUser();
    const inserted = await store.insertProvisioning({ id: randomUUID(), ownerUserId: user, serverName: SERVER, localpart: `p${"t".repeat(20)}`, sealed: null });
    if (!inserted.ok || inserted.data === "duplicate") throw new Error("insert failed");
    const now = new Date();
    const leased = await store.claimLease(inserted.data, now, new Date(now.getTime() + 30_000));
    if (!leased.ok || !leased.data) throw new Error("lease failed");
    expect(await store.beginDeactivation(leased.data, new Date(now.getTime() + 1_000))).toEqual({ ok: true, data: null });
    const begun = await store.beginDeactivation(leased.data, new Date(now.getTime() + 31_000));
    expect(begun.ok && begun.data?.state).toBe("deactivating");
  });

  it("takes identity-reset slots by compare-and-set: three per window, a lost race takes none", async () => {
    const store = dbAccountStore(db);
    const { row } = await activeUser();
    const day = 24 * 60 * 60 * 1000;
    const t0 = new Date();
    let current = row;
    for (let i = 1; i <= 3; i += 1) {
      const taken = await store.takeResetSlot(current, new Date(t0.getTime() + i), 3, day);
      if (!taken.ok || taken.data === null || taken.data === "limited") throw new Error(`slot ${i} not taken`);
      expect(taken.data.identity_reset_window_count).toBe(i);
      current = taken.data;
    }
    expect(await store.takeResetSlot(current, new Date(t0.getTime() + 10), 3, day)).toEqual({ ok: true, data: "limited" });
    // A stale read loses the compare-and-set.
    expect(await store.takeResetSlot(row, new Date(t0.getTime() + day + 1), 3, day)).toEqual({ ok: true, data: null });
    const next = await store.takeResetSlot(current, new Date(t0.getTime() + day + 1), 3, day);
    expect(next.ok && next.data !== null && next.data !== "limited" && next.data.identity_reset_window_count).toBe(1);
    // Two concurrent takes from the same read: one wins.
    const { row: fresh } = await activeUser();
    const both = await Promise.all([store.takeResetSlot(fresh, new Date(), 3, day), store.takeResetSlot(fresh, new Date(), 3, day)]);
    expect(both.filter((r) => r.ok && r.data !== null && r.data !== "limited")).toHaveLength(1);
  });

  it("finds active accounts among a list of owners on one home only", async () => {
    const { user: a } = await activeUser();
    const { user: b, row: rowB } = await activeUser();
    await db.from("matrix_accounts").update({ state: "deactivated", deactivated_at: new Date().toISOString(), reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null }).eq("id", rowB.id);
    const found = await dbAccountStore(db).findActiveForOwners([a, b, randomUUID()], SERVER);
    expect(found.ok && found.data.map((r) => r.owner_user_id)).toEqual([a]);
    expect(await dbAccountStore(db).findActiveForOwners([a], `x${SERVER}`)).toEqual({ ok: true, data: [] });
  });

  it("reads the sign-in time a real GoTrue access token carries", async () => {
    const user = await newUser();
    const before = Math.floor(Date.now() / 1000) - 5;
    const signedIn = await stackUserAuth().signInWithPassword({ email: emails.get(user)!, password: "StackTest1!" });
    expect(signedIn.error).toBeNull();
    const at = lastAuthenticatedAt(signedIn.data.session!.access_token);
    expect(at).not.toBeNull();
    expect(at!).toBeGreaterThanOrEqual(before);
    expect(at!).toBeLessThanOrEqual(Math.floor(Date.now() / 1000) + 5);
  });
});
