// The fresh-sign-in rule (middleware/recentSignIn.ts) against a real GoTrue
// (npm run test:stack): what each way of getting a session writes into the
// access token's `amr`, and which of them the rule lets through.
//
// "An hour ago" is made by moving the session's own amr row back in
// auth.mfa_amr_claims and refreshing the token, which is exactly what an old
// session's refreshed token carries.
import { createHmac, randomUUID } from "node:crypto";
import type { GoTrueClient } from "@supabase/auth-js";
import { afterAll, describe, expect, it } from "vitest";
import { authenticationClaims, judgeSignIn } from "../../middleware/recentSignIn";
import { stackAuth, stackConfigured, stackSql, stackUserAuth } from "./stackDb";

const maybeDescribe = stackConfigured ? describe : describe.skip;
const PASSWORD = "StackTest1!";
const users: string[] = [];

async function newUser(): Promise<string> {
  const email = `fresh-${randomUUID()}@example.com`;
  const created = await stackAuth().admin.createUser({ email, password: PASSWORD, email_confirm: true });
  if (created.error || !created.data.user) throw created.error ?? new Error("could not create a user");
  users.push(created.data.user.id);
  return email;
}

async function signIn(email: string): Promise<GoTrueClient> {
  const client = stackUserAuth();
  const { error } = await client.signInWithPassword({ email, password: PASSWORD });
  expect(error).toBeNull();
  return client;
}

async function accessToken(client: GoTrueClient): Promise<string> {
  const { data } = await client.getSession();
  return data.session!.access_token;
}

/** What requireMfaIfEnrolled followed by requireRecentSignIn decides for this token. */
async function verdict(token: string) {
  const { data, error } = await stackAuth().mfa.getAuthenticatorAssuranceLevel(token);
  expect(error).toBeNull();
  return judgeSignIn(authenticationClaims(token), { mfaEnrolled: data!.nextLevel === "aal2", nowSeconds: Date.now() / 1000 });
}

function sessionId(token: string): string {
  return JSON.parse(Buffer.from(token.split(".")[1], "base64url").toString("utf8")).session_id;
}

/** Move this session's `method` entry an hour back, then refresh so the token carries it. */
async function age(client: GoTrueClient, method: string): Promise<string> {
  const id = sessionId(await accessToken(client));
  const moved = await stackSql(
    "update auth.mfa_amr_claims set updated_at = now() - interval '1 hour' where session_id = $1 and authentication_method = $2 returning id",
    [id, method],
  );
  expect(moved).toHaveLength(1);
  const { error } = await client.refreshSession();
  expect(error).toBeNull();
  return accessToken(client);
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

/** Enrol and verify a TOTP factor with nothing but the session, as anyone holding it can. */
async function enrolTotp(client: GoTrueClient): Promise<{ factorId: string; secret: string }> {
  const enrolled = await client.mfa.enroll({ factorType: "totp", friendlyName: `f-${randomUUID().slice(0, 8)}` });
  expect(enrolled.error).toBeNull();
  const factorId = enrolled.data!.id;
  const secret = (enrolled.data as { totp: { secret: string } }).totp.secret;
  const verified = await client.mfa.challengeAndVerify({ factorId, code: totp(secret) });
  expect(verified.error).toBeNull();
  return { factorId, secret };
}

maybeDescribe("the fresh-sign-in rule on a real GoTrue", () => {
  afterAll(async () => {
    for (const id of users) await stackAuth().admin.deleteUser(id);
  });

  it("lets through a password sign-in made just now", async () => {
    const client = await signIn(await newUser());
    const token = await accessToken(client);
    expect(authenticationClaims(token)!.amr.map((e) => e.method)).toEqual(["password"]);
    expect(await verdict(token)).toEqual({ ok: true });
  });

  it("refuses the same session an hour later, after a refresh", async () => {
    const client = await signIn(await newUser());
    expect(await verdict(await age(client, "password"))).toEqual({ ok: false, reason: "stale" });
  });

  it("refuses a stolen session that enrols and verifies a new TOTP factor without the password", async () => {
    const client = await signIn(await newUser());
    await age(client, "password");
    await enrolTotp(client);
    const token = await accessToken(client);
    const claims = authenticationClaims(token)!;
    // GoTrue wrote a fresh `totp` entry and raised the session to aal2 ...
    expect(claims.aal).toBe("aal2");
    const totpAt = claims.amr.find((e) => e.method === "totp")!.timestamp;
    expect(Date.now() / 1000 - totpAt).toBeLessThan(60);
    // ... which the old "newest entry" reading would have taken as a sign-in.
    expect(await verdict(token)).toEqual({ ok: false, reason: "stale" });
  });

  it("holds a person with MFA to both factors, recently, in this session", async () => {
    const email = await newUser();
    const first = await signIn(email);
    const { factorId, secret } = await enrolTotp(first);

    // A fresh password sign-in alone (aal1) is not enough.
    const client = await signIn(email);
    expect(await verdict(await accessToken(client))).toEqual({ ok: false, reason: "second_factor_missing" });

    // Password then TOTP, just now: allowed.
    const verified = await client.mfa.challengeAndVerify({ factorId, code: totp(secret, Date.now() + 30_000) });
    expect(verified.error).toBeNull();
    expect(await verdict(await accessToken(client))).toEqual({ ok: true });

    // The same aal2 session an hour later: refused.
    expect(await verdict(await age(client, "password"))).toEqual({ ok: false, reason: "stale" });
  });

  it("refuses a session from a password-recovery link", async () => {
    const email = await newUser();
    const link = await stackAuth().admin.generateLink({ type: "recovery", email });
    expect(link.error).toBeNull();
    const client = stackUserAuth();
    const { error } = await client.verifyOtp({ type: "recovery", token_hash: link.data.properties!.hashed_token });
    expect(error).toBeNull();
    const token = await accessToken(client);
    // This GoTrue records an emailed link verified this way as `otp`, the same as
    // any other emailed link, so `otp` never counts.
    expect(authenticationClaims(token)!.amr.map((e) => e.method)).toEqual(["otp"]);
    expect(await verdict(token)).toEqual({ ok: false, reason: "no_sign_in" });
  });
});
