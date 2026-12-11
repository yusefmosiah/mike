// Authorising an identity reset: what must hold before the backend
// completes the password stage, the order of audit, notice and release, the
// durable rolling limit, closing the session afterwards (on finish, at the
// deadline, before the next reset), and that nothing secret is written
// anywhere.
import { describe, expect, it, vi } from "vitest";
import type { Db } from "../../../lib/db";
import {
  authorizeIdentityReset,
  closeDueIdentityReset,
  finishIdentityReset,
  IDENTITY_RESET_CLOSE_AFTER_SECONDS,
  IDENTITY_RESET_WINDOW_SECONDS,
} from "../matrixIdentity.reset";
import { DbJobDeferredError } from "../../../lib/dbq/types";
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
  const scheduled: Array<{ accountId: string; runAt: Date }> = [];
  const scheduleClose = async (accountId: string, runAt: Date) => {
    scheduled.push({ accountId, runAt });
  };
  const reset = (session: unknown = "S1", userId = ALICE) =>
    authorizeIdentityReset(db, { userId, session, network: "203.0.113.0/24" }, { ...t.overrides, notice: sender, scheduleClose });
  const finish = (session: unknown = "S1", userId = ALICE) => finishIdentityReset(db, { userId, session }, t.overrides);
  const sinkId = () => {
    const sink = t.memory.rows().find((r) => r.kind === "reset_sink");
    return sink ? userIdOf(sink) : null;
  };
  return { t, alice, sender, sent, reset, finish, scheduled, sinkId };
}

/** What the person's own client gets when it repeats its upload with the session. */
const personRetry = (t: ReturnType<typeof testBridge>, session: string, row: Parameters<typeof userIdOf>[0]) =>
  t.hs.sessions.get(session)?.completedFor === userIdOf(row);

describe("authorizeIdentityReset", () => {
  it("is refused for 24 hours after a password or sign-in-method change, and fails closed when that cannot be read", async () => {
    const { t, alice, sent, reset } = await setup();
    const before = t.hs.calls.length;
    t.credentialsChanged(new Date(t.now().getTime() - 60_000));
    expect(await reset()).toMatchObject({ ok: false, kind: "forbidden", code: "recent_credential_change" });
    t.credentialsChanged("fails");
    expect(await reset()).toMatchObject({ ok: false, kind: "error" });
    // Nothing touched: no stage read or completed, no sink, no notice, no slot, no audit.
    expect(t.hs.calls.slice(before)).toEqual([]);
    expect(sent).toEqual([]);
    expect(t.audits).toEqual([]);
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_times).toEqual([]);
    t.credentialsChanged(new Date(t.now().getTime() - 24 * 3_600_000 - 1));
    expect(await reset()).toEqual({ ok: true, data: { status: "authorized" } });
  });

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
    const row = t.memory.rows().find((r) => r.id === alice.id)!;
    expect(row.identity_reset_times).toHaveLength(1);
    // The session is recorded, sealed, to be closed two minutes later at the latest.
    expect(row.identity_reset_session_ciphertext).toEqual(expect.any(String));
    // Sealed, not stored as is (a substring check could match random base64 by chance).
    expect(row.identity_reset_session_ciphertext).not.toBe("S1");
    expect(Buffer.from(row.identity_reset_session_ciphertext!, "base64").toString("utf8")).not.toBe("S1");
    expect(row.identity_reset_session_tag).toEqual(expect.any(String));
    expect(Date.parse(row.identity_reset_session_close_after!) - Date.parse("2026-12-11T10:00:00.000Z")).toBe(IDENTITY_RESET_CLOSE_AFTER_SECONDS * 1000);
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

  it("releases nothing when the audit cannot be written, and closes the session", async () => {
    const { t, alice, reset, sinkId } = await setup();
    t.failAudit();
    expect(await reset()).toMatchObject({ ok: false, kind: "error" });
    expect(personRetry(t, "S1", alice)).toBe(false);
    expect(t.hs.sessions.get("S1")!.completedFor).toBe(sinkId());
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_session_ciphertext).toBeNull();
  });

  it("releases nothing when the notice is not accepted, or the close cannot be scheduled", async () => {
    const { t, alice, reset } = await setup({ accept: false });
    expect(await reset()).toMatchObject({ ok: false, kind: "error" });
    expect(personRetry(t, "S1", alice)).toBe(false);
    const other = await setup();
    t.hs.openSession("S2");
    const unscheduled = await authorizeIdentityReset(
      db,
      { userId: ALICE, session: "S1", network: null },
      { ...other.t.overrides, notice: other.sender, scheduleClose: async () => { throw new Error("queue down"); } },
    );
    expect(unscheduled).toMatchObject({ ok: false, kind: "error" });
    expect(personRetry(other.t, "S1", other.alice)).toBe(false);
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

  it("does not submit again when the same request is repeated (a lost answer)", async () => {
    const { t, reset } = await setup();
    await reset();
    const before = t.hs.calls.length;
    expect(await reset()).toEqual({ ok: true, data: { status: "authorized" } });
    expect(t.hs.calls.slice(before).filter((c) => c.op === "uiaPasswordStage").map((c) => (c.args as { withPassword: boolean }).withPassword)).toEqual([false]);
    expect(t.audits).toHaveLength(1);
  });

  it("refuses, and records, a session already completed that is not this account's recorded reset", async () => {
    const { t, alice, reset } = await setup();
    const bob = await t.provision(BOB);
    t.hs.sessions.get("S1")!.completedFor = userIdOf(bob);
    expect(await reset()).toMatchObject({ ok: false, kind: "conflict", code: "identity_reset_session_used" });
    expect(t.audits).toEqual([
      {
        userId: ALICE,
        action: "chat.identity_reset.refused",
        status: "failed",
        surface: "chat",
        detail: { matrix_account_id: alice.id, reason: "session_already_completed", network: "203.0.113.0/24" },
      },
    ]);
    expect(t.hs.calls.filter((c) => c.op === "uiaPasswordStage" && (c.args as { withPassword: boolean }).withPassword)).toEqual([]);
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_times).toEqual([]);
  });

  it("allows three in any rolling 24 hours, in the row's own time, then answers rate limited", async () => {
    const { t, reset, finish } = await setup();
    for (const [i, id] of ["S1", "S2", "S3"].entries()) {
      t.hs.openSession(id);
      expect(await reset(id)).toEqual({ ok: true, data: { status: "authorized" } });
      expect(await finish(id)).toEqual({ ok: true, data: { status: "closed" } });
      if (i < 2) t.advance(60 * 60 * 1000);
    }
    t.hs.openSession("S4");
    // Just before the first reset leaves the 24 hours: still three inside.
    t.advance(IDENTITY_RESET_WINDOW_SECONDS * 1000 - 2 * 60 * 60 * 1000 - 1);
    expect(await reset("S4")).toMatchObject({ ok: false, code: "identity_reset_rate_limited" });
    expect(t.hs.sessions.get("S4")!.completedFor).toBeNull();
    // A fixed window from the first reset would now allow three more; a rolling one allows one.
    t.advance(2);
    expect(await reset("S4")).toEqual({ ok: true, data: { status: "authorized" } });
    await finish("S4");
    t.hs.openSession("S5");
    expect(await reset("S5")).toMatchObject({ ok: false, code: "identity_reset_rate_limited" });
  });

  it("raises an alert and releases nothing more when the homeserver refuses the stored password", async () => {
    const { t, alice, reset } = await setup();
    t.hs.accounts.get(userIdOf(alice))!.password = "changed-behind-our-back";
    expect(await reset()).toMatchObject({ ok: false, kind: "error" });
    expect(t.logs.some((l) => l.message.startsWith("ALERT stored re-authentication password was refused"))).toBe(true);
    expect(t.audits.map((a) => a.action)).toEqual(["chat.identity_reset.authorized", "chat.identity_reset.failed", "chat.identity_reset.closed"]);
    expect(personRetry(t, "S1", alice)).toBe(false);
  });

  it("closes the session when the client reports it finished: the person's own retry no longer works", async () => {
    const { t, alice, reset, finish, scheduled, sinkId } = await setup();
    await reset();
    expect(personRetry(t, "S1", alice)).toBe(true);
    expect(scheduled).toEqual([{ accountId: alice.id, runAt: new Date(Date.parse("2026-12-11T10:00:00.000Z") + IDENTITY_RESET_CLOSE_AFTER_SECONDS * 1000) }]);
    expect(await finish()).toEqual({ ok: true, data: { status: "closed" } });
    expect(personRetry(t, "S1", alice)).toBe(false);
    expect(t.hs.sessions.get("S1")!.completedFor).toBe(sinkId());
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_session_ciphertext).toBeNull();
    expect(t.audits.map((a) => a.action)).toEqual(["chat.identity_reset.authorized", "chat.identity_reset.closed"]);
    // Idempotent.
    expect(await finish()).toEqual({ ok: true, data: { status: "closed" } });
    expect(t.memory.rows().filter((r) => r.kind === "reset_sink")).toHaveLength(1);
  });

  it("finishes only the caller's own recorded session", async () => {
    const { t, alice, reset, finish } = await setup();
    await t.provision(BOB);
    await reset();
    expect(await finish("S1", BOB)).toEqual({ ok: true, data: { status: "closed" } });
    expect(personRetry(t, "S1", alice)).toBe(true);
    expect(await finish("OTHER")).toMatchObject({ ok: false, code: "identity_reset_session_invalid" });
    expect(personRetry(t, "S1", alice)).toBe(true);
  });

  it("closes the session at the deadline even when the client never reports back", async () => {
    const { t, alice, reset, sinkId } = await setup();
    await reset();
    const job = { id: "job-1", payload: { matrix_account_id: alice.id } };
    await expect(closeDueIdentityReset(db, job, t.overrides)).rejects.toBeInstanceOf(DbJobDeferredError);
    expect(personRetry(t, "S1", alice)).toBe(true);
    t.advance(IDENTITY_RESET_CLOSE_AFTER_SECONDS * 1000);
    await closeDueIdentityReset(db, job, t.overrides);
    expect(t.hs.sessions.get("S1")!.completedFor).toBe(sinkId());
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_session_ciphertext).toBeNull();
    // Nothing left to do: a second run is a no-op.
    const before = t.hs.calls.length;
    await closeDueIdentityReset(db, job, t.overrides);
    expect(t.hs.calls.length).toBe(before);
  });

  it("retries the deadline job on its own capped schedule, alerts after 10 minutes, and never gives up early", async () => {
    const { t, alice, reset } = await setup();
    await reset();
    t.advance(IDENTITY_RESET_CLOSE_AFTER_SECONDS * 1000);
    const job = { id: "job-1", payload: { matrix_account_id: alice.id } };
    const attempt = async () => {
      t.hs.failNext("uiaSubmit", { kind: "server_error", status: 502 });
      const error = await closeDueIdentityReset(db, job, t.overrides).then(() => null, (e: unknown) => e);
      // A deferral, never a thrown failure: it spends no attempts, so the job cannot reach `failed`.
      expect(error).toBeInstanceOf(DbJobDeferredError);
      return Date.parse((error as DbJobDeferredError).runAt) - t.now().getTime();
    };
    const delays: number[] = [];
    const alerts = () => t.logs.filter((l) => l.message.startsWith("ALERT an identity-reset session has not been closed")).length;
    for (let i = 0; i < 8; i += 1) {
      delays.push(await attempt());
      if (i === 3) expect(alerts()).toBe(0);
      t.advance(delays.at(-1)!);
    }
    // 30 seconds while young, then the time it has been failing, capped at 5 minutes.
    expect(delays).toEqual([30_000, 30_000, 60_000, 120_000, 240_000, 300_000, 300_000, 300_000]);
    expect(alerts()).toBeGreaterThan(0);
    // The alert names the job and the row, nothing else.
    expect(t.logs.find((l) => l.message.startsWith("ALERT an identity-reset"))!.fields).toEqual({ job_id: "job-1", account_id: alice.id });
    expect(personRetry(t, "S1", alice)).toBe(true);

    // While the bridge is off it waits an hour at a time.
    await expect(closeDueIdentityReset(db, job, { ...t.overrides, config: null })).rejects.toBeInstanceOf(DbJobDeferredError);
    // Once the homeserver answers, the session is closed.
    await closeDueIdentityReset(db, job, t.overrides);
    expect(personRetry(t, "S1", alice)).toBe(false);
    // Nothing left open: with the bridge off the job now simply ends.
    await expect(closeDueIdentityReset(db, job, { ...t.overrides, config: null })).resolves.toBeUndefined();
  });

  it("forgets the record 48 hours after authorisation without the homeserver, and only then", async () => {
    const { t, alice, reset } = await setup();
    await reset();
    const job = { id: "job-1", payload: { matrix_account_id: alice.id } };
    t.advance(48 * 3_600_000 - 1);
    t.hs.failNext("adminUserId", { kind: "server_error", status: 502 });
    await expect(closeDueIdentityReset(db, job, t.overrides)).rejects.toBeInstanceOf(DbJobDeferredError);
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_session_ciphertext).not.toBeNull();
    t.advance(1);
    const before = t.hs.calls.length;
    await closeDueIdentityReset(db, job, t.overrides);
    expect(t.hs.calls.length).toBe(before);
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_session_ciphertext).toBeNull();
    expect(t.audits.at(-1)).toMatchObject({ action: "chat.identity_reset.closed", detail: { matrix_account_id: alice.id, reason: "expired" } });
  });

  it("raises an alert and audits close_failed when the recorded session cannot be decrypted", async () => {
    const { t, alice, reset } = await setup();
    await reset();
    t.memory.patch(alice.id, { identity_reset_session_tag: Buffer.alloc(16).toString("base64") });
    t.advance(IDENTITY_RESET_CLOSE_AFTER_SECONDS * 1000);
    await closeDueIdentityReset(db, { id: "job-1", payload: { matrix_account_id: alice.id } }, t.overrides);
    expect(t.logs.map((l) => l.message)).toContain(
      "ALERT a recorded identity-reset session does not decrypt and could not be closed; it may stay usable on the homeserver for up to 48 hours from its authorisation",
    );
    expect(t.audits.at(-1)).toEqual({
      userId: ALICE,
      action: "chat.identity_reset.close_failed",
      surface: "chat",
      detail: {
        matrix_account_id: alice.id,
        reason: "deadline",
        cause: "session_unreadable",
        usable_until: new Date(Date.parse("2026-12-11T10:00:00.000Z") + 48 * 3_600_000).toISOString(),
      },
    });
    expect(t.audits.some((a) => a.action === "chat.identity_reset.closed")).toBe(false);
    // Not closed on the homeserver, but forgotten, so a later reset is not blocked.
    expect(personRetry(t, "S1", alice)).toBe(true);
    expect(t.memory.rows().find((r) => r.id === alice.id)!.identity_reset_session_ciphertext).toBeNull();
  });

  it("closes an earlier reset's session before authorising the next one", async () => {
    const { t, alice, reset } = await setup();
    await reset();
    t.hs.openSession("S2");
    expect(await reset("S2")).toEqual({ ok: true, data: { status: "authorized" } });
    expect(personRetry(t, "S1", alice)).toBe(false);
    expect(personRetry(t, "S2", alice)).toBe(true);
  });

  it("creates one sink per home, owned by no one, with its password sealed and no device", async () => {
    const { t, reset, finish } = await setup();
    await reset();
    await finish();
    const sinks = t.memory.rows().filter((r) => r.kind === "reset_sink");
    expect(sinks).toHaveLength(1);
    expect(sinks[0]).toMatchObject({ owner_user_id: null, state: "active", reauth_secret_ciphertext: expect.any(String) });
    expect(t.hs.accounts.get(userIdOf(sinks[0]))!.devices).toEqual([]);
    expect(t.hs.accounts.get(userIdOf(sinks[0]))!.admin).toBe(false);
  });

  it("authorises nothing while the sink cannot close sessions, and works again once a retired sink is replaced", async () => {
    const { t, alice, reset, finish } = await setup();
    await reset();
    await finish();
    const sink = t.memory.rows().find((r) => r.kind === "reset_sink")!;
    // Its password no longer opens (a rotated encryption secret, or a purge).
    t.memory.patch(sink.id, { reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null });
    t.hs.openSession("S2");
    expect(await reset("S2")).toMatchObject({ ok: false, kind: "error" });
    expect(t.hs.sessions.get("S2")!.completedFor).toBeNull();
    expect(t.logs.some((l) => l.message.startsWith("ALERT the reset sink's stored password does not decrypt"))).toBe(true);
    // The operator retires it; the next reset makes a new one.
    t.memory.patch(sink.id, { state: "deactivated", deactivated_at: new Date().toISOString() });
    expect(await reset("S2")).toEqual({ ok: true, data: { status: "authorized" } });
    expect(personRetry(t, "S2", alice)).toBe(true);
    expect(t.memory.rows().filter((r) => r.kind === "reset_sink").map((r) => r.state).sort()).toEqual(["active", "deactivated"]);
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
    // Session ids with a `~`, which no base64 ciphertext can contain, so a
    // random sealed value never matches by chance.
    t.hs.openSession("first~session");
    await reset("first~session");
    t.hs.accounts.get(userIdOf(alice))!.password = "x";
    t.hs.openSession("second~session");
    await reset("second~session");
    const text = JSON.stringify([t.audits, t.logs, sent, t.hs.calls]);
    expect(text).not.toContain(password);
    const stored = JSON.stringify([t.audits, t.logs, sent, t.memory.rows()]);
    expect(stored).not.toContain("first~session");
    expect(stored).not.toContain("second~session");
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
