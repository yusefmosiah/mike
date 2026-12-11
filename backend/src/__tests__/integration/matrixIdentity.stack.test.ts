// public.matrix_accounts on a real Postgres (npm run test:stack): the unique
// keys and compare-and-set writes that make provisioning race-safe, the
// identity-column trigger, the format check and the deny-all grants. The
// homeserver is the in-memory fake; the database is the real one.
import { randomUUID } from "node:crypto";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { asRole, stackAuth, stackConfigured, stackDb } from "./stackDb";
import { ensureAccount } from "../../modules/matrix-identity/matrixIdentity.provision";
import { dbAccountStore } from "../../modules/matrix-identity/matrixIdentity.store";
import { fakeHomeserver } from "../../modules/matrix-identity/__tests__/fakes";

const maybeDescribe = stackConfigured ? describe : describe.skip;
const db = stackDb()!;
const SERVER = `home-${randomUUID().slice(0, 8)}.test`;
const users: string[] = [];

async function newUser(): Promise<string> {
  const created = await stackAuth().admin.createUser({
    email: `matrix-${randomUUID()}@example.com`,
    password: "StackTest1!",
    email_confirm: true,
  });
  if (created.error || !created.data.user) throw created.error ?? new Error("could not create a user");
  users.push(created.data.user.id);
  return created.data.user.id;
}

maybeDescribe("matrix_accounts on Postgres", () => {
  let owner = "";
  let other = "";
  beforeAll(async () => {
    owner = await newUser();
    other = await newUser();
  });
  afterAll(async () => {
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

  it("goes with the account when the account is deleted", async () => {
    const user = await newUser();
    const hs = fakeHomeserver(SERVER);
    const result = await ensureAccount(
      { store: dbAccountStore(db), homeserver: hs.homeserver, serverName: SERVER, identityReset: "off", reauthEncryptionSecret: null, leaseMs: 30_000 },
      user,
    );
    expect(result.ok).toBe(true);
    await stackAuth().admin.deleteUser(user);
    const left = await db.from("matrix_accounts").select("id").eq("owner_user_id", user);
    expect(left.data).toEqual([]);
  });
});
