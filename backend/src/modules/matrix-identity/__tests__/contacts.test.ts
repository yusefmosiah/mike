// Finding colleagues: only within an organisation the caller belongs to
// (the roster's own check), only members with an active chat account, never
// creating anything, and no answer about anyone else.
import { describe, expect, it } from "vitest";
import { resolveColleagues } from "../matrixIdentity.contacts";
import { tablesDb, testBridge, userIdOf } from "./bridge";

const ORG = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const OTHER_ORG = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const ME = "10000000-0000-4000-8000-000000000001";
const ANN = "10000000-0000-4000-8000-000000000002"; // same org, on chat
const BEN = "10000000-0000-4000-8000-000000000003"; // same org, never opened chat
const CAL = "10000000-0000-4000-8000-000000000004"; // same org, chat closed
const DEE = "10000000-0000-4000-8000-000000000005"; // other org only, on chat
const OUTSIDER = "10000000-0000-4000-8000-000000000006"; // in no org of mine

async function world() {
  const t = testBridge();
  const ann = await t.provision(ANN);
  const cal = await t.provision(CAL);
  const dee = await t.provision(DEE);
  await t.provision(ME);
  t.memory.patch(cal.id, { state: "deactivated", deactivated_at: new Date().toISOString() });
  const { db, reads } = tablesDb({
    org_members: [
      { org_id: ORG, user_id: ME, role: "member" },
      { org_id: ORG, user_id: ANN, role: "admin" },
      { org_id: ORG, user_id: BEN, role: "member" },
      { org_id: ORG, user_id: CAL, role: "member" },
      { org_id: OTHER_ORG, user_id: DEE, role: "admin" },
    ],
    user_profiles: [
      { user_id: ME, email: "me@firm.test", display_name: "Me Myself" },
      { user_id: ANN, email: "ann@firm.test", display_name: "Ann Archer" },
      { user_id: BEN, email: "ben@firm.test", display_name: "Ben Baker" },
      { user_id: CAL, email: "cal@firm.test", display_name: "Cal Cole" },
      { user_id: DEE, email: "dee@else.test", display_name: "Dee Dunn" },
    ],
  });
  const resolve = (body: unknown, userId = ME, emailConfirmed = true) => resolveColleagues(db, { userId, emailConfirmed, body }, t.overrides);
  return { t, ann, dee, resolve, reads };
}

describe("resolveColleagues", () => {
  it("returns members of the caller's organisation who have an active chat account, and only name and chat id", async () => {
    const { t, ann, resolve } = await world();
    const before = t.memory.rows().length;
    const result = await resolve({ org_id: ORG });
    expect(result).toEqual({ ok: true, data: { contacts: [{ display_name: "Ann Archer", user_id: userIdOf(ann) }], next_cursor: null } });
    // Never provisions: Ben has no account before or after.
    expect(t.memory.rows()).toHaveLength(before);
    expect(t.hs.calls.filter((c) => c.op === "registerUser")).toHaveLength(4);
    expect(JSON.stringify(result)).not.toContain("@firm.test");
  });

  it("answers the roster's 404 for an organisation the caller is not in, existing or not", async () => {
    const { resolve } = await world();
    for (const orgId of [OTHER_ORG, "cccccccc-cccc-4ccc-8ccc-cccccccccccc"]) {
      expect(await resolve({ org_id: orgId })).toEqual({ ok: false, kind: "not_found", detail: "Organization not found" });
    }
    expect(await resolve({ org_id: ORG }, OUTSIDER)).toEqual({ ok: false, kind: "not_found", detail: "Organization not found" });
  });

  it("finds one member by account id, and nothing for someone outside the organisation", async () => {
    const { ann, resolve } = await world();
    expect(await resolve({ org_id: ORG, member_user_id: ANN })).toMatchObject({ ok: true, data: { contacts: [{ user_id: userIdOf(ann) }] } });
    expect(await resolve({ org_id: ORG, member_user_id: DEE })).toEqual({ ok: true, data: { contacts: [], next_cursor: null } });
    expect(await resolve({ org_id: ORG, member_user_id: BEN })).toEqual({ ok: true, data: { contacts: [], next_cursor: null } });
  });

  it("searches names and emails only inside the roster: an outsider's address finds nothing", async () => {
    const { ann, resolve } = await world();
    expect(await resolve({ org_id: ORG, query: "ARCH" })).toMatchObject({ ok: true, data: { contacts: [{ user_id: userIdOf(ann) }] } });
    expect(await resolve({ org_id: ORG, query: "ann@" })).toMatchObject({ ok: true, data: { contacts: [{ user_id: userIdOf(ann) }] } });
    expect(await resolve({ org_id: ORG, query: "dee@else.test" })).toEqual({ ok: true, data: { contacts: [], next_cursor: null } });
    expect(await resolve({ org_id: ORG, query: "me@" })).toEqual({ ok: true, data: { contacts: [], next_cursor: null } });
  });

  it("pages in a stable order with a cursor", async () => {
    const t = testBridge();
    const ids = Array.from({ length: 5 }, (_, i) => `20000000-0000-4000-8000-00000000000${i}`);
    for (const id of ids) await t.provision(id);
    const { db } = tablesDb({
      org_members: [{ org_id: ORG, user_id: ME, role: "member" }, ...ids.map((user_id) => ({ org_id: ORG, user_id, role: "member" }))],
      user_profiles: [],
    });
    const seen: string[] = [];
    let cursor: string | null = null;
    for (let page = 0; page < 5; page += 1) {
      const result = await resolveColleagues(db, { userId: ME, emailConfirmed: true, body: { org_id: ORG, limit: 2, ...(cursor ? { cursor } : {}) } }, t.overrides);
      if (!result.ok) throw new Error("failed");
      seen.push(...result.data.contacts.map((c) => c.user_id));
      cursor = result.data.next_cursor;
      if (!cursor) break;
    }
    expect(seen).toHaveLength(5);
    expect(new Set(seen).size).toBe(5);
  });

  it("validates its input", async () => {
    const { resolve } = await world();
    for (const body of [
      null,
      [],
      {},
      { org_id: "not-a-uuid" },
      { org_id: ORG, member_user_id: "x" },
      { org_id: ORG, query: "" },
      { org_id: ORG, query: 5 },
      { org_id: ORG, query: "x".repeat(101) },
      { org_id: ORG, limit: 0 },
      { org_id: ORG, limit: 101 },
      { org_id: ORG, limit: 2.5 },
      { org_id: ORG, cursor: "zzz" },
    ]) {
      expect(await resolve(body), JSON.stringify(body)).toMatchObject({ ok: false, kind: "validation" });
    }
  });

  it("is inert while the bridge is off and needs a confirmed email", async () => {
    const { t, resolve } = await world();
    expect(await resolve({ org_id: ORG }, ME, false)).toMatchObject({ ok: false, code: "email_unconfirmed" });
    const off = await resolveColleagues(tablesDb({}).db, { userId: ME, emailConfirmed: true, body: { org_id: ORG } }, { ...t.overrides, config: null });
    expect(off).toMatchObject({ ok: false, code: "chat_identity_unavailable" });
  });
});
