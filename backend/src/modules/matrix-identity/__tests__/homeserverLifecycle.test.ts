// The homeserver client's device, deactivation and identity-reset calls,
// against a scripted fetch: what is sent (route, token, body) and how each
// answer is classified. The answers are the ones real Synapse 1.167 gives
// (shown on the harness, matrixIdentity.harness.test.ts).
import { describe, expect, it } from "vitest";
import { createHomeserverAdmin, type UiaSessionState } from "../matrixIdentity.homeserver";

const ADMIN_TOKEN = "syt_admin_token_value";
const LEAK = "internal: synapse db at 10.0.0.3";

type Answer = { status: number; body: unknown; raw?: string };
type Sent = { method: string; url: string; authorization: string | null; body: Record<string, any> | null };

function scripted(answers: Answer[]) {
  const sent: Sent[] = [];
  const fetchImpl = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input).replace("http://hs.test", "");
    const headers = new Headers(init?.headers);
    sent.push({
      method: init?.method ?? "GET",
      url,
      authorization: headers.get("authorization"),
      body: init?.body ? JSON.parse(String(init.body)) : null,
    });
    const answer = answers.shift() ?? { status: 500, body: { errcode: "M_UNKNOWN", error: LEAK } };
    return answer.raw !== undefined
      ? new Response(answer.raw, { status: answer.status, headers: { "content-type": "text/html" } })
      : new Response(JSON.stringify(answer.body), { status: answer.status, headers: { "content-type": "application/json" } });
  }) as typeof fetch;
  const client = createHomeserverAdmin({
    baseUrl: "http://hs.test",
    registrationSharedSecret: "s".repeat(40),
    adminAccessToken: ADMIN_TOKEN,
    timeoutMs: 1_000,
    fetchImpl,
  });
  return { client, sent };
}

describe("devices and deactivation", () => {
  it("lists devices with display name and last activity, for the named account only", async () => {
    const { client, sent } = scripted([
      {
        status: 200,
        body: {
          devices: [
            { device_id: "AAA", display_name: "Laptop", last_seen_ts: 1765447200000, last_seen_ip: "10.1.2.3" },
            { device_id: "BBB", display_name: null, last_seen_ts: null },
          ],
          total: 2,
        },
      },
    ]);
    expect(await client.listDeviceDetails("@pabc:home-a.test")).toEqual({
      ok: true,
      data: [
        { deviceId: "AAA", displayName: "Laptop", lastSeenTs: 1765447200000 },
        { deviceId: "BBB", displayName: null, lastSeenTs: null },
      ],
    });
    expect(sent[0]).toMatchObject({ method: "GET", url: "/_synapse/admin/v2/users/%40pabc%3Ahome-a.test/devices", authorization: `Bearer ${ADMIN_TOKEN}` });
  });

  it("refuses a malformed device list rather than reading it as empty", async () => {
    const { client } = scripted([{ status: 200, body: { devices: [{ display_name: "no id" }] } }, { status: 200, body: {} }]);
    expect(await client.listDeviceDetails("@p:x")).toEqual({ ok: false, failure: { kind: "invalid_response" } });
    expect(await client.listDeviceDetails("@p:x")).toEqual({ ok: false, failure: { kind: "invalid_response" } });
  });

  it("deactivates with erase, and reports a missing account as not_found without its text", async () => {
    const { client, sent } = scripted([
      { status: 200, body: { id_server_unbind_result: "success" } },
      { status: 404, body: { errcode: "M_NOT_FOUND", error: `User not found ${LEAK}` } },
      { status: 502, body: { error: LEAK } },
    ]);
    expect(await client.deactivateUser("@pabc:home-a.test")).toEqual({ ok: true, data: null });
    expect(sent[0]).toMatchObject({
      method: "POST",
      url: "/_synapse/admin/v1/deactivate/%40pabc%3Ahome-a.test",
      authorization: `Bearer ${ADMIN_TOKEN}`,
      body: { erase: true },
    });
    expect(await client.deactivateUser("@pabc:home-a.test")).toEqual({ ok: false, failure: { kind: "not_found" } });
    const failed = await client.deactivateUser("@pabc:home-a.test");
    expect(failed).toEqual({ ok: false, failure: { kind: "server_error", status: 502 } });
    expect(JSON.stringify(failed)).not.toContain(LEAK);
  });

  it("never reads a bare 404 (a proxy blocking the admin API) as a missing account", async () => {
    const html = "<html><body>404 Not Found</body></html>";
    const { client } = scripted([
      { status: 404, body: null, raw: html },
      { status: 404, body: null, raw: html },
      { status: 404, body: { errcode: "M_UNRECOGNIZED", error: LEAK } },
      { status: 404, body: null, raw: html },
    ]);
    expect(await client.listDevices("@pabc:home-a.test")).toEqual({ ok: false, failure: { kind: "rejected", status: 404, errcode: null } });
    expect(await client.deactivateUser("@pabc:home-a.test")).toEqual({ ok: false, failure: { kind: "rejected", status: 404, errcode: null } });
    expect(await client.getUser("@pabc:home-a.test")).toEqual({ ok: false, failure: { kind: "rejected", status: 404, errcode: "M_UNRECOGNIZED" } });
    expect(await client.listDeviceDetails("@pabc:home-a.test")).toEqual({ ok: false, failure: { kind: "rejected", status: 404, errcode: null } });
  });

  it("reads the admin account's own id", async () => {
    const { client, sent } = scripted([
      { status: 200, body: { user_id: "@bridgeadmin:home-a.test", device_id: "X" } },
      { status: 200, body: { user_id: 7 } },
    ]);
    expect(await client.adminUserId()).toEqual({ ok: true, data: "@bridgeadmin:home-a.test" });
    expect(sent[0]).toMatchObject({ method: "GET", url: "/_matrix/client/v3/account/whoami", authorization: `Bearer ${ADMIN_TOKEN}` });
    expect(await client.adminUserId()).toEqual({ ok: false, failure: { kind: "invalid_response" } });
  });
});

describe("the admin account's throwaway master key", () => {
  it("uploads one only when the admin account has none, for the admin account itself", async () => {
    const admin = "@bridgeadmin:home-a.test";
    const { client, sent } = scripted([
      { status: 200, body: { device_keys: { [admin]: {} }, failures: {} } },
      { status: 200, body: {} },
      { status: 200, body: { device_keys: { [admin]: {} }, master_keys: { [admin]: { user_id: admin, usage: ["master"], keys: {} } } } },
    ]);
    expect(await client.ensureAdminCrossSigning(admin)).toEqual({ ok: true, data: null });
    expect(sent[1]).toMatchObject({
      method: "POST",
      url: "/_matrix/client/v3/keys/device_signing/upload",
      authorization: `Bearer ${ADMIN_TOKEN}`,
    });
    const master = sent[1].body!.master_key;
    expect(master.user_id).toBe(admin);
    expect(master.usage).toEqual(["master"]);
    const [keyId, key] = Object.entries(master.keys as Record<string, string>)[0];
    expect(keyId).toBe(`ed25519:${key}`);
    expect(Buffer.from(key, "base64")).toHaveLength(32);
    expect(sent[1].body!.auth).toBeUndefined();
    // Already set up: nothing is uploaded.
    expect(await client.ensureAdminCrossSigning(admin)).toEqual({ ok: true, data: null });
    expect(sent).toHaveLength(3);
  });
});

describe("the password stage of a reset session", () => {
  const ADMIN = "@bridgeadmin:home-a.test";
  const PERSON = "@pabcdefghijklmnopqrst:home-a.test";
  const PASSWORD = "the-reauthentication-password";

  async function classify(answer: Answer, withPassword = false): Promise<{ result: unknown; sent: Sent }> {
    const { client, sent } = scripted([answer]);
    const result = await client.uiaPasswordStage({
      adminUserId: ADMIN,
      session: "SeSsIoN",
      user: withPassword ? { userId: PERSON, password: PASSWORD } : undefined,
    });
    return { result, sent: sent[0] };
  }
  const state = (data: UiaSessionState) => ({ ok: true, data });

  it("reads a session with no password, on the signing-key route, as the admin account with a fresh key", async () => {
    const { result, sent } = await classify({ status: 401, body: { session: "SeSsIoN", flows: [{ stages: ["m.login.password"] }], completed: [] } });
    expect(result).toEqual(state("open"));
    expect(sent).toMatchObject({ method: "POST", url: "/_matrix/client/v3/keys/device_signing/upload", authorization: `Bearer ${ADMIN_TOKEN}` });
    expect(sent.body!.auth).toEqual({ session: "SeSsIoN" });
    expect(sent.body!.master_key.user_id).toBe(ADMIN);
    expect(JSON.stringify(sent.body)).not.toContain(PASSWORD);
    const again = await classify({ status: 401, body: { flows: [] } });
    expect(Object.keys(again.sent.body!.master_key.keys)).not.toEqual(Object.keys(sent.body!.master_key.keys));
  });

  it("submits the password stage for the person, by user id", async () => {
    const { result, sent } = await classify({ status: 403, body: { errcode: "M_FORBIDDEN", error: "Invalid auth" } }, true);
    expect(result).toEqual(state("completed"));
    expect(sent.body!.auth).toEqual({
      type: "m.login.password",
      session: "SeSsIoN",
      identifier: { type: "m.id.user", user: PERSON },
      password: PASSWORD,
    });
  });

  it("classifies every answer Synapse gives", async () => {
    expect((await classify({ status: 401, body: { flows: [{ stages: ["m.login.password"] }], completed: ["m.login.password"] } })).result).toEqual(state("completed"));
    expect((await classify({ status: 403, body: { errcode: "M_FORBIDDEN", error: "Invalid auth" } })).result).toEqual(state("completed"));
    expect(
      (await classify({ status: 403, body: { errcode: "M_UNKNOWN", error: "Requested operation has changed during the UI authentication session." } })).result,
    ).toEqual(state("other_operation"));
    expect((await classify({ status: 400, body: { errcode: "M_UNKNOWN", error: "Unknown session ID: x" } })).result).toEqual(state("unknown_session"));
    expect((await classify({ status: 401, body: { errcode: "M_FORBIDDEN", error: "Invalid password", flows: [], completed: [] } }, true)).result).toEqual(
      state("wrong_password"),
    );
    expect((await classify({ status: 200, body: {} })).result).toEqual(state("not_challenged"));
  });

  it("turns anything else into a typed failure carrying no homeserver text", async () => {
    for (const answer of [
      { status: 401, body: { errcode: "M_UNKNOWN_TOKEN", error: LEAK } },
      { status: 403, body: { errcode: "M_LIMIT_EXCEEDED", error: LEAK } },
      { status: 429, body: { errcode: "M_LIMIT_EXCEEDED", error: LEAK } },
      { status: 500, body: { errcode: "M_UNKNOWN", error: LEAK } },
    ]) {
      const { result } = await classify(answer, true);
      expect((result as { ok: boolean }).ok).toBe(false);
      expect(JSON.stringify(result)).not.toContain(LEAK);
      expect(JSON.stringify(result)).not.toContain(PASSWORD);
    }
  });
});
