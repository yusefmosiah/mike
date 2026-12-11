// The credential-change cooling-off rule (matrixIdentity.context.ts,
// credentialCooldown) against a real GoTrue and its database (npm run
// test:stack). The fresh-sign-in rule alone can be passed by a stolen
// session that changes the password and signs in again with it; these tests
// show both such attacks pass that rule and are then refused here, that an
// ordinary person is not, and that the refusal ends after the period.
//
// The chat side is the in-memory account table and the fake homeserver; the
// credential-change time comes from the real
// public.auth_latest_credential_change over Mike's own database client.
import { createHmac, randomUUID } from "node:crypto";
import type { GoTrueClient } from "@supabase/auth-js";
import { afterAll, describe, expect, it, vi } from "vitest";
import type { Db } from "../../lib/db";
import { authenticationClaims, judgeSignIn } from "../../middleware/recentSignIn";
import { authorizeIdentityReset } from "../../modules/matrix-identity/matrixIdentity.reset";
import { removeAllMatrixDevices, removeMatrixDevice } from "../../modules/matrix-identity/matrixIdentity.devices";
import { testBridge, userIdOf } from "../../modules/matrix-identity/__tests__/bridge";
import { asRole, stackAuth, stackConfigured, stackDb, stackSql, stackUserAuth } from "./stackDb";

const maybeDescribe = stackConfigured ? describe : describe.skip;
const PASSWORD = "StackTest1!";
const STOLEN_PASSWORD = "Attacker-Chosen-2!";
const HOUR = 3_600_000;
const users: string[] = [];
const REFUSED = { ok: false, kind: "forbidden", code: "recent_credential_change" };

async function newUser(): Promise<{ email: string; id: string }> {
  const email = `cooldown-${randomUUID()}@example.com`;
  const created = await stackAuth().admin.createUser({ email, password: PASSWORD, email_confirm: true });
  if (created.error || !created.data.user) throw created.error ?? new Error("could not create a user");
  users.push(created.data.user.id);
  return { email, id: created.data.user.id };
}

async function signIn(email: string, password = PASSWORD): Promise<GoTrueClient> {
  const client = stackUserAuth();
  const { error } = await client.signInWithPassword({ email, password });
  expect(error).toBeNull();
  return client;
}

async function accessToken(client: GoTrueClient): Promise<string> {
  const { data } = await client.getSession();
  return data.session!.access_token;
}

/** What requireMfaIfEnrolled followed by requireRecentSignIn decides for this token. */
async function freshSignIn(token: string) {
  const { data, error } = await stackAuth().mfa.getAuthenticatorAssuranceLevel(token);
  expect(error).toBeNull();
  return judgeSignIn(authenticationClaims(token), { mfaEnrolled: data!.nextLevel === "aal2", nowSeconds: Date.now() / 1000 });
}

/** Make the session an old one: its password entry an hour back, refreshed into the token. */
async function steal(client: GoTrueClient): Promise<void> {
  const id = JSON.parse(Buffer.from((await accessToken(client)).split(".")[1], "base64url").toString("utf8")).session_id;
  await stackSql(
    "update auth.mfa_amr_claims set updated_at = now() - interval '1 hour' where session_id = $1 and authentication_method = 'password'",
    [id],
  );
  expect((await client.refreshSession()).error).toBeNull();
  expect(await freshSignIn(await accessToken(client))).toEqual({ ok: false, reason: "stale" });
}

function totp(secretBase32: string, at = Date.now()): string {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  let bits = "";
  for (const ch of secretBase32.replace(/=+$/, "").toUpperCase()) bits += alphabet.indexOf(ch).toString(2).padStart(5, "0");
  const key = Buffer.from(bits.match(/.{8}/g)!.map((b) => parseInt(b, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(at / 30_000)));
  const mac = createHmac("sha1", key).update(counter).digest();
  const offset = mac[mac.length - 1] & 0xf;
  return String((mac.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, "0");
}

async function enrolTotp(client: GoTrueClient): Promise<{ factorId: string; secret: string }> {
  const enrolled = await client.mfa.enroll({ factorType: "totp", friendlyName: `f-${randomUUID().slice(0, 8)}` });
  expect(enrolled.error).toBeNull();
  const factorId = enrolled.data!.id;
  const secret = (enrolled.data as { totp: { secret: string } }).totp.secret;
  expect((await client.mfa.challengeAndVerify({ factorId, code: totp(secret) })).error).toBeNull();
  return { factorId, secret };
}

/** The person on chat, with two devices; the bridge reads credential changes from the real database. */
async function onChat(ownerId: string) {
  const t = testBridge();
  // The bridge's clock starts at the real time, as GoTrue's records do.
  t.advance(Date.now() - t.now().getTime());
  const row = await t.provision(ownerId);
  t.signIn(userIdOf(row), "LAPTOP");
  t.signIn(userIdOf(row), "PHONE");
  t.hs.openSession("S1");
  const overrides = { ...t.overrides, credentialChangedAt: undefined };
  const db = stackDb()! as unknown as Db;
  const notice = { configured: true, send: vi.fn(async () => true) };
  const scheduleClose = async () => undefined;
  return {
    t,
    removeOne: () => removeMatrixDevice(db, { userId: ownerId, deviceId: "LAPTOP", network: null }, overrides),
    removeAll: () => removeAllMatrixDevices(db, { userId: ownerId, network: null }, overrides),
    reset: () => authorizeIdentityReset(db, { userId: ownerId, session: "S1", network: null }, { ...overrides, notice, scheduleClose }),
  };
}

const latest = async (id: string) =>
  (await stackSql("select public.auth_latest_credential_change($1) as at", [id]))[0].at as Date | null;

maybeDescribe("the credential-change cooling-off rule on a real GoTrue", () => {
  afterAll(async () => {
    for (const id of users) await stackAuth().admin.deleteUser(id);
  });

  it("refuses a stolen session that changes the password and signs in again (no MFA)", async () => {
    const { email, id } = await newUser();
    const stolen = await signIn(email);
    await steal(stolen);
    // GoTrue asks the session for no current password.
    expect((await stolen.updateUser({ password: STOLEN_PASSWORD })).error).toBeNull();
    const fresh = await signIn(email, STOLEN_PASSWORD);
    // The fresh-sign-in rule is satisfied ...
    expect(await freshSignIn(await accessToken(fresh))).toEqual({ ok: true });
    // ... the cooling-off rule is not.
    expect(Date.now() - (await latest(id))!.getTime()).toBeLessThan(60_000);
    const chat = await onChat(id);
    expect(await chat.removeOne()).toMatchObject(REFUSED);
    expect(await chat.removeAll()).toMatchObject(REFUSED);
    expect(await chat.reset()).toMatchObject(REFUSED);
    expect(chat.t.hs.calls.filter((c) => c.op === "deleteDevices" || c.op === "uiaPasswordStage")).toEqual([]);

    // After the period (the bridge's clock moved on), allowed again.
    chat.t.advance(24 * HOUR + 60_000);
    expect(await chat.removeOne()).toEqual({ ok: true, data: null });
    expect(await chat.reset()).toEqual({ ok: true, data: { status: "authorized" } });
  });

  it("refuses a stolen session that enrols its own TOTP factor, changes the password, signs in and verifies", async () => {
    const { email, id } = await newUser();
    const stolen = await signIn(email);
    await steal(stolen);
    const { factorId, secret } = await enrolTotp(stolen);
    expect((await stolen.updateUser({ password: STOLEN_PASSWORD })).error).toBeNull();
    const fresh = await signIn(email, STOLEN_PASSWORD);
    expect((await fresh.mfa.challengeAndVerify({ factorId, code: totp(secret, Date.now() + 30_000) })).error).toBeNull();
    // Both factors, recently, in this session: the fresh-sign-in rule is satisfied ...
    expect(await freshSignIn(await accessToken(fresh))).toEqual({ ok: true });
    // ... the cooling-off rule is not.
    const chat = await onChat(id);
    expect(await chat.removeAll()).toMatchObject(REFUSED);
    expect(await chat.reset()).toMatchObject(REFUSED);

    // The factor alone, without the password change, also counts: move the
    // password change's audit rows back a day and the new factor still holds it.
    await stackSql(
      "update auth.audit_log_entries set created_at = created_at - interval '25 hours' where payload ->> 'actor_id' = $1",
      [id],
    );
    expect(await chat.removeAll()).toMatchObject(REFUSED);
    // With the factor's creation moved back too, allowed.
    await stackSql("update auth.mfa_factors set created_at = created_at - interval '25 hours' where user_id = $1", [id]);
    expect(await chat.removeAll()).toMatchObject({ ok: true, data: { removed: 2 } });
  });

  it("lets an ordinary person whose credentials have not changed through at once", async () => {
    const { email, id } = await newUser();
    const client = await signIn(email);
    expect(await freshSignIn(await accessToken(client))).toEqual({ ok: true });
    // Signing up, signing in and refreshing are not credential changes.
    expect((await client.refreshSession()).error).toBeNull();
    expect(await latest(id)).toBeNull();
    const chat = await onChat(id);
    expect(await chat.removeOne()).toEqual({ ok: true, data: null });
    expect(await chat.reset()).toEqual({ ok: true, data: { status: "authorized" } });
  });

  it("counts an admin's change to the person and a removed factor, and not an MFA sign-in or a recovery request", async () => {
    const { email, id } = await newUser();
    // A person with MFA signing in with both factors: nothing changes.
    const first = await signIn(email);
    const { factorId, secret } = await enrolTotp(first);
    await stackSql("update auth.mfa_factors set created_at = created_at - interval '25 hours' where user_id = $1", [id]);
    const again = await signIn(email);
    expect((await again.mfa.challengeAndVerify({ factorId, code: totp(secret, Date.now() + 30_000) })).error).toBeNull();
    // A password-recovery request anyone can make for the address: nothing changes.
    await stackAuth().resetPasswordForEmail(email);
    const quiet = await latest(id);
    expect(quiet === null || Date.now() - quiet.getTime() > 24 * HOUR).toBe(true);

    // The person removes a factor (the session that does it is aal2).
    expect((await again.mfa.unenroll({ factorId })).error).toBeNull();
    expect(Date.now() - (await latest(id))!.getTime()).toBeLessThan(60_000);
    await stackSql("update auth.audit_log_entries set created_at = created_at - interval '25 hours' where payload ->> 'actor_id' = $1", [id]);

    // An administrator changes the person's password.
    expect((await stackAuth().admin.updateUserById(id, { password: STOLEN_PASSWORD })).error).toBeNull();
    expect(Date.now() - (await latest(id))!.getTime()).toBeLessThan(60_000);
  });

  it("is executable by the service role only", async () => {
    const { id } = await newUser();
    expect((await asRole("anon", null, "select public.auth_latest_credential_change($1)", [id])).code).toBe("42501");
    expect((await asRole("authenticated", id, "select public.auth_latest_credential_change($1)", [id])).code).toBe("42501");
    const grants = await stackSql(
      `select p.proconfig, p.prosecdef, has_function_privilege('service_role', p.oid, 'execute') as service
         from pg_proc p where p.oid = 'public.auth_latest_credential_change(uuid)'::regprocedure`,
    );
    expect(grants).toEqual([{ proconfig: ['search_path=""'], prosecdef: true, service: true }]);
  });
});
