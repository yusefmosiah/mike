// Authorising an identity reset: what must hold before the backend
// completes the password stage, the order of audit, notice and release, the
// durable limit, and that nothing secret is written anywhere.
import { describe, expect, it, vi } from "vitest";
import type { Db } from "../../../lib/db";
import { authorizeIdentityReset, IDENTITY_RESET_WINDOW_MS } from "../matrixIdentity.reset";
import type { ResetNoticeSender } from "../matrixIdentity.notice";
import { resetNoticeSender, resetNoticeText } from "../matrixIdentity.notice";
import { testBridge, userIdOf } from "./bridge";

const db = {} as Db;
const ALICE = "11111111-1111-4111-8111-111111111111";
const BOB = "22222222-2222-4222-8222-222222222222";

function notices(accept = true) {
  const sent: Array<{ userId: string; at: Date }> = [];
  const sender: ResetNoticeSender = {
    configured: true,
    send: vi.fn(async (notice) => {
      sent.push(notice);
      return accept;
    }),
  };
  return { sender, sent };
}

async function setup(options: { accept?: boolean } = {}) {
  const t = testBridge();
  const alice = await t.provision(ALICE);
  const { sender, sent } = notices(options.accept ?? true);
  t.hs.openSession("S1");
  const reset = (session: unknown = "S1", userId = ALICE) =>
    authorizeIdentityReset(db, { userId, session, network: "203.0.113.0/24" }, { ...t.overrides, notice: sender });
  return { t, alice, sender, sent, reset };
}

describe("authorizeIdentityReset", () => {
  it("completes the password stage of the caller's session for the caller's own account", async () => {
    const { t, alice, sent, reset } = await setup();
    expect(await reset()).toEqual({ ok: true, data: { status: "authorized" } });
    expect(t.hs.sessions.get("S1")).toEqual({ route: "signing_keys", completedFor: userIdOf(alice) });
    expect(sent).toEqual([{ userId: ALICE, at: expect.any(Date) }]);
    expect(t.audits).toEqual([
      {
        userId: ALICE,
        action: "chat.identity_reset.authorized",
        surface: "chat",
        detail: { matrix_account_id: alice.id, network: "203.0.113.0/24" },
      },
    ]);
    // Read without a password, submitted once, confirmed without a password.
    const stages = t.hs.calls.filter((c) => c.op === "uiaPasswordStage").map((c) => (c.args as { withPassword: boolean }).withPassword);
    expect(stages).toEqual([false, true, false]);
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_window_count).toBe(1);
  });

  it("audits, then sends the notice, then releases: nothing is released without both", async () => {
    const order: string[] = [];
    const { t, sender, reset } = await setup();
    const audit = t.overrides.audit!;
    t.overrides.audit = async (event) => {
      order.push("audit");
      await audit(event);
    };
    const send = sender.send;
    sender.send = async (notice) => {
      order.push("notice");
      return send(notice);
    };
    const stage = t.hs.homeserver.uiaPasswordStage;
    t.hs.homeserver.uiaPasswordStage = async (args) => {
      if (args.user) order.push("release");
      return stage(args);
    };
    await reset();
    expect(order).toEqual(["audit", "notice", "release"]);
  });

  it("releases nothing when the audit cannot be written", async () => {
    const { t, reset } = await setup();
    t.failAudit();
    expect(await reset()).toMatchObject({ ok: false, kind: "error" });
    expect(t.hs.sessions.get("S1")!.completedFor).toBeNull();
  });

  it("releases nothing when the notice is not accepted", async () => {
    const { t, reset } = await setup({ accept: false });
    expect(await reset()).toMatchObject({ ok: false, kind: "error" });
    expect(t.hs.sessions.get("S1")!.completedFor).toBeNull();
  });

  it("is refused, typed, while no notice sender is configured (as in this repository today)", async () => {
    const t = testBridge();
    await t.provision(ALICE);
    t.hs.openSession("S1");
    expect(resetNoticeSender().configured).toBe(false);
    const result = await authorizeIdentityReset(db, { userId: ALICE, session: "S1", network: null }, t.overrides);
    expect(result).toMatchObject({ ok: false, kind: "conflict", code: "identity_reset_not_configured" });
    expect(t.hs.calls.filter((c) => c.op === "uiaPasswordStage")).toEqual([]);
  });

  it("is refused, typed, in no-reset mode and for an account with no stored password", async () => {
    const off = testBridge({ config: { identityReset: "off", reauthEncryptionSecret: null } });
    await off.provision(ALICE);
    const { sender } = notices();
    expect(await authorizeIdentityReset(db, { userId: ALICE, session: "S1", network: null }, { ...off.overrides, notice: sender })).toMatchObject({
      ok: false,
      code: "identity_reset_unavailable",
    });
    // Reset allowed, but this account kept no password (adopted after a crash, or created while off).
    const { t, alice, reset } = await setup();
    t.memory.patch(alice.id, { reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null });
    const result = await reset();
    expect(result).toMatchObject({ ok: false, kind: "conflict", code: "identity_reset_unavailable" });
    if (!result.ok && result.kind !== "error") expect(result.detail).toMatch(/new chat account is the only way/);
    expect(t.hs.calls.filter((c) => c.op === "uiaPasswordStage")).toEqual([]);
  });

  it("is refused when the stored password no longer decrypts (rotated encryption secret)", async () => {
    const { t, reset } = await setup();
    t.overrides.config = { ...t.config!, reauthEncryptionSecret: "another-secret-0123456789abcdef0123456789" };
    expect(await reset()).toMatchObject({ ok: false, code: "identity_reset_unavailable" });
    expect(t.logs.some((l) => l.message.includes("does not decrypt"))).toBe(true);
  });

  it("never completes a session opened on another route, and never sends the password to it", async () => {
    const { t, reset } = await setup();
    t.hs.openSession("DEACTIVATE", "other");
    expect(await reset("DEACTIVATE")).toMatchObject({ ok: false, kind: "validation", code: "identity_reset_session_invalid" });
    expect(t.hs.calls.filter((c) => c.op === "uiaPasswordStage" && (c.args as { withPassword: boolean }).withPassword)).toEqual([]);
    expect(t.audits).toEqual([]);
  });

  it("refuses an unknown or malformed session id", async () => {
    const { t, reset } = await setup();
    expect(await reset("NOPE")).toMatchObject({ ok: false, code: "identity_reset_session_invalid" });
    // (A missing session arrives as undefined from the route; the helper's default stands in for "S1".)
    expect(await authorizeIdentityReset(db, { userId: ALICE, session: undefined, network: null }, t.overrides)).toMatchObject({
      ok: false,
      code: "identity_reset_session_invalid",
    });
    for (const bad of [null, 7, "", "has space", "x".repeat(129), { session: "S1" }]) {
      expect(await reset(bad)).toMatchObject({ ok: false, code: "identity_reset_session_invalid" });
    }
    expect(t.hs.calls.filter((c) => c.op === "uiaPasswordStage" && (c.args as { withPassword: boolean }).withPassword)).toEqual([]);
  });

  it("uses the CALLER's account only: Bob completing Alice's session authorises Bob's account, never Alice's", async () => {
    const { t, alice, reset } = await setup();
    const bob = await t.provision(BOB);
    expect(await reset("S1", BOB)).toEqual({ ok: true, data: { status: "authorized" } });
    const submitted = t.hs.calls.find((c) => c.op === "uiaPasswordStage" && (c.args as { withPassword: boolean }).withPassword)!;
    expect((submitted.args as { userId: string }).userId).toBe(userIdOf(bob));
    expect(t.hs.sessions.get("S1")!.completedFor).toBe(userIdOf(bob));
    expect(t.hs.sessions.get("S1")!.completedFor).not.toBe(userIdOf(alice));
  });

  it("does not submit again for a session that is already complete", async () => {
    const { t, reset } = await setup();
    await reset();
    const before = t.hs.calls.length;
    expect(await reset()).toEqual({ ok: true, data: { status: "authorized" } });
    expect(t.hs.calls.slice(before).filter((c) => c.op === "uiaPasswordStage").map((c) => (c.args as { withPassword: boolean }).withPassword)).toEqual([false]);
    expect(t.audits).toHaveLength(1);
  });

  it("allows three a day, durably, then answers rate limited until the window has passed", async () => {
    const { t, reset } = await setup();
    for (const id of ["S1", "S2", "S3"]) {
      t.hs.openSession(id);
      expect(await reset(id)).toEqual({ ok: true, data: { status: "authorized" } });
    }
    t.hs.openSession("S4");
    expect(await reset("S4")).toMatchObject({ ok: false, code: "identity_reset_rate_limited" });
    expect(t.hs.sessions.get("S4")!.completedFor).toBeNull();
    t.advance(IDENTITY_RESET_WINDOW_MS);
    expect(await reset("S4")).toEqual({ ok: true, data: { status: "authorized" } });
  });

  it("raises an alert and releases nothing more when the homeserver refuses the stored password", async () => {
    const { t, alice, reset } = await setup();
    t.hs.accounts.get(userIdOf(alice))!.password = "changed-behind-our-back";
    expect(await reset()).toMatchObject({ ok: false, kind: "error" });
    expect(t.logs.some((l) => l.message.startsWith("ALERT stored re-authentication password was refused"))).toBe(true);
    expect(t.audits.map((a) => a.action)).toEqual(["chat.identity_reset.authorized", "chat.identity_reset.failed"]);
  });

  it("answers inert while the bridge is off, and typed refusals for a missing or closed account", async () => {
    const { t, alice, sender } = await setup();
    expect(await authorizeIdentityReset(db, { userId: ALICE, session: "S1", network: null }, { ...t.overrides, config: null, notice: sender })).toMatchObject({
      ok: false,
      code: "chat_identity_unavailable",
    });
    expect(
      await authorizeIdentityReset(db, { userId: "33333333-3333-4333-8333-333333333333", session: "S1", network: null }, { ...t.overrides, notice: sender }),
    ).toMatchObject({ ok: false, code: "chat_account_not_found" });
    t.memory.patch(alice.id, { state: "deactivated", deactivated_at: new Date().toISOString() });
    expect(await authorizeIdentityReset(db, { userId: ALICE, session: "S1", network: null }, { ...t.overrides, notice: sender })).toMatchObject({
      ok: false,
      code: "chat_account_closed",
    });
  });

  it("writes neither the password nor the session id to the audit log, the logs or the notice", async () => {
    const { t, alice, sent, reset } = await setup();
    const password = t.passwordOf(alice)!;
    await reset();
    t.hs.accounts.get(userIdOf(alice))!.password = "x";
    t.hs.openSession("S2");
    await reset("S2");
    const text = JSON.stringify([t.audits, t.logs, sent, t.hs.calls]);
    expect(text).not.toContain(password);
    expect(JSON.stringify([t.audits, t.logs, sent])).not.toContain("S1");
  });
});

describe("the notice text", () => {
  it("says what happened and what to do, without the product name", () => {
    const { subject, body } = resetNoticeText(new Date("2026-12-11T10:00:00.000Z"));
    expect(subject).toBe("Your chat identity was reset");
    expect(body).toContain("2026-12-11 10:00:00 UTC");
    expect(body).toMatch(/If you did not do this/);
  });
});
