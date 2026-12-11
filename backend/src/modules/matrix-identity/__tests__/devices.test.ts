// The caller's own devices: listing, removing one, removing all. Every
// account is the caller's own; another person's device cannot be named.
import { describe, expect, it } from "vitest";
import type { Db } from "../../../lib/db";
import { coarseNetwork } from "../matrixIdentity.context";
import { listMatrixDevices, removeAllMatrixDevices, removeMatrixDevice } from "../matrixIdentity.devices";
import { testBridge, userIdOf } from "./bridge";

const db = {} as Db;
const ALICE = "11111111-1111-4111-8111-111111111111";
const BOB = "22222222-2222-4222-8222-222222222222";

async function twoPeople() {
  const t = testBridge();
  const alice = await t.provision(ALICE);
  const bob = await t.provision(BOB);
  t.signIn(userIdOf(alice), "ALAPTOP", { displayName: "Laptop", lastSeenTs: Date.parse("2026-12-11T09:00:00.000Z") });
  t.signIn(userIdOf(alice), "APHONE");
  t.signIn(userIdOf(bob), "BLAPTOP");
  return { t, alice, bob };
}

describe("listMatrixDevices", () => {
  it("lists the caller's own devices only", async () => {
    const { t } = await twoPeople();
    expect(await listMatrixDevices(db, { userId: ALICE }, t.overrides)).toEqual({
      ok: true,
      data: {
        devices: [
          { device_id: "ALAPTOP", display_name: "Laptop", last_seen_at: "2026-12-11T09:00:00.000Z" },
          { device_id: "APHONE", display_name: null, last_seen_at: null },
        ],
      },
    });
  });

  it("is inert while the bridge is off", async () => {
    const { t } = await twoPeople();
    expect(await listMatrixDevices(db, { userId: ALICE }, { ...t.overrides, config: null })).toMatchObject({
      ok: false,
      code: "chat_identity_unavailable",
    });
  });

  it("answers typed refusals for an account that is missing, blocked or closed", async () => {
    const { t, alice } = await twoPeople();
    expect(await listMatrixDevices(db, { userId: "33333333-3333-4333-8333-333333333333" }, t.overrides)).toMatchObject({
      ok: false,
      kind: "not_found",
      code: "chat_account_not_found",
    });
    t.memory.patch(alice.id, { state: "conflict" });
    expect(await listMatrixDevices(db, { userId: ALICE }, t.overrides)).toMatchObject({ ok: false, code: "chat_identity_blocked" });
    t.memory.patch(alice.id, { state: "deactivated" });
    expect(await listMatrixDevices(db, { userId: ALICE }, t.overrides)).toMatchObject({ ok: false, code: "chat_account_closed" });
    expect(t.hs.calls.filter((c) => c.op === "listDeviceDetails")).toEqual([]);
  });

  it("turns a homeserver failure into a generic error", async () => {
    const { t } = await twoPeople();
    t.hs.failNext("listDeviceDetails", { kind: "server_error", status: 502 });
    const result = await listMatrixDevices(db, { userId: ALICE }, t.overrides);
    expect(result).toMatchObject({ ok: false, kind: "error" });
  });
});

describe("removeMatrixDevice", () => {
  it("removes one of the caller's devices and audits it with ids and a coarse network only", async () => {
    const { t, alice } = await twoPeople();
    const result = await removeMatrixDevice(db, { userId: ALICE, deviceId: "APHONE", network: "203.0.113.0/24" }, t.overrides);
    expect(result).toEqual({ ok: true, data: null });
    expect(t.hs.accounts.get(userIdOf(alice))!.devices).toEqual(["ALAPTOP"]);
    expect(t.audits).toEqual([
      {
        userId: ALICE,
        action: "chat.device.removed",
        surface: "chat",
        detail: { matrix_account_id: alice.id, devices_removed: 1, network: "203.0.113.0/24" },
      },
    ]);
  });

  it("cannot remove another person's device: it is not in the caller's own account", async () => {
    const { t, bob } = await twoPeople();
    const result = await removeMatrixDevice(db, { userId: ALICE, deviceId: "BLAPTOP", network: null }, t.overrides);
    expect(result).toMatchObject({ ok: false, kind: "not_found", code: "chat_device_not_found" });
    expect(t.hs.accounts.get(userIdOf(bob))!.devices).toEqual(["BLAPTOP"]);
    expect(t.hs.calls.filter((c) => c.op === "deleteDevices")).toEqual([]);
    expect(t.audits).toEqual([]);
  });

  it("refuses a malformed device id before any call", async () => {
    const { t } = await twoPeople();
    for (const deviceId of ["", "a b", "x".repeat(256), "naïve"]) {
      expect(await removeMatrixDevice(db, { userId: ALICE, deviceId, network: null }, t.overrides)).toMatchObject({
        ok: false,
        kind: "validation",
      });
    }
    expect(t.hs.calls.filter((c) => c.op === "listDevices" || c.op === "deleteDevices")).toEqual([]);
  });
});

describe("removeAllMatrixDevices", () => {
  it("removes every device of the caller's account and nobody else's", async () => {
    const { t, alice, bob } = await twoPeople();
    const result = await removeAllMatrixDevices(db, { userId: ALICE, network: null }, t.overrides);
    expect(result).toEqual({ ok: true, data: { removed: 2 } });
    expect(t.hs.accounts.get(userIdOf(alice))!.devices).toEqual([]);
    expect(t.hs.accounts.get(userIdOf(bob))!.devices).toEqual(["BLAPTOP"]);
    expect(t.audits).toMatchObject([{ action: "chat.devices.removed_all", detail: { devices_removed: 2, matrix_account_id: alice.id } }]);
  });

  it("does not audit, and reports an error, when the homeserver refuses the deletion", async () => {
    const { t } = await twoPeople();
    t.hs.failNext("deleteDevices", { kind: "unreachable", reason: "network" });
    expect(await removeAllMatrixDevices(db, { userId: ALICE, network: null }, t.overrides)).toMatchObject({ ok: false, kind: "error" });
    expect(t.audits).toEqual([]);
  });
});

describe("coarseNetwork", () => {
  it("keeps an IPv4 /24 and an IPv6 /48, never the address", () => {
    expect(coarseNetwork("203.0.113.77")).toBe("203.0.113.0/24");
    expect(coarseNetwork("::ffff:198.51.100.9")).toBe("198.51.100.0/24");
    expect(coarseNetwork("2001:db8:1234:5678::9")).toBe("2001:db8:1234::/48");
    expect(coarseNetwork("2001:db8::1")).toBe("2001:db8:0::/48");
    expect(coarseNetwork(undefined)).toBeNull();
    expect(coarseNetwork("not an address")).toBeNull();
  });
});

describe("the cooling-off period after a credential change", () => {
  const HOUR = 3_600_000;
  const refused = { ok: false, kind: "forbidden", code: "recent_credential_change" };

  it("refuses removing a device or all devices within 24 hours of a change, and allows them after", async () => {
    const { t } = await twoPeople();
    t.credentialsChanged(new Date(t.now().getTime() - 23 * HOUR));
    expect(await removeMatrixDevice(db, { userId: ALICE, deviceId: "APHONE", network: null }, t.overrides)).toMatchObject(refused);
    expect(await removeAllMatrixDevices(db, { userId: ALICE, network: null }, t.overrides)).toMatchObject(refused);
    // Nothing reached the homeserver, nothing was audited.
    expect(t.hs.calls.filter((c) => c.op === "deleteDevices" || c.op === "listDevices")).toEqual([]);
    expect(t.audits).toEqual([]);

    t.advance(HOUR);
    expect(await removeMatrixDevice(db, { userId: ALICE, deviceId: "APHONE", network: null }, t.overrides)).toEqual({ ok: true, data: null });
    expect(await removeAllMatrixDevices(db, { userId: ALICE, network: null }, t.overrides)).toMatchObject({ ok: true });
  });

  it("allows them when nothing has changed, and honours a configured period", async () => {
    const { t } = await twoPeople();
    expect(await removeMatrixDevice(db, { userId: ALICE, deviceId: "APHONE", network: null }, t.overrides)).toEqual({ ok: true, data: null });
    t.credentialsChanged(new Date(t.now().getTime() - 2 * HOUR));
    const shorter = { ...t.overrides, config: { ...t.config!, credentialChangeCooldownHours: 1 } };
    expect(await removeAllMatrixDevices(db, { userId: ALICE, network: null }, shorter)).toMatchObject({ ok: true });
    const longer = { ...t.overrides, config: { ...t.config!, credentialChangeCooldownHours: 3 } };
    expect(await removeAllMatrixDevices(db, { userId: ALICE, network: null }, longer)).toMatchObject(refused);
  });

  it("fails closed when the change time cannot be read", async () => {
    const { t } = await twoPeople();
    t.credentialsChanged("fails");
    expect(await removeMatrixDevice(db, { userId: ALICE, deviceId: "APHONE", network: null }, t.overrides)).toMatchObject({ ok: false, kind: "error" });
    expect(await removeAllMatrixDevices(db, { userId: ALICE, network: null }, t.overrides)).toMatchObject({ ok: false, kind: "error" });
    expect(t.hs.calls.filter((c) => c.op === "deleteDevices")).toEqual([]);
  });
});
