// The signed-in person's own Matrix devices: list them, remove one, remove
// them all ("sign out of chat everywhere").
//
// The split with the client (decision D-S4-SIGNOUT): signing out in a browser
// removes that browser's device, and the CLIENT does that itself with its own
// access token (Matrix `/logout`). The backend never holds a person's Matrix
// access token, so it cannot do that part. What only the backend can do is
// remove devices the person can no longer reach (a lost laptop, a device they
// do not recognise): Matrix's own device deletion needs interactive auth with
// a password the person does not know, so the bridge uses the admin API,
// for the caller's own account only, after a recent sign-in (routes).
//
// Every account here is resolved from the signed-in caller's id. A device id
// in a request is only ever looked up in, and deleted from, the caller's own
// account: device ids belong to one user on the homeserver, and the admin
// routes used are scoped to the caller's user id.
import type { MatrixDevicesRemovedResponse, MatrixDevicesResponse } from "@mike/contracts";
import type { Db } from "../../lib/db";
import { failure, ok, type ServiceResult } from "../../lib/serviceResult";
import {
  activeAccountOf,
  bridge,
  credentialCooldown,
  homeserverFailure,
  UNAVAILABLE,
  type BridgeOverrides,
} from "./matrixIdentity.context";
import type { HomeserverAdmin, HomeserverFailure } from "./matrixIdentity.homeserver";
import { matrixUserId } from "./matrixIdentity.shared";

/** Printable ASCII, as Matrix device ids are; the homeserver is the authority on which exist. */
const DEVICE_ID = /^[\x21-\x7e]{1,255}$/;

export interface DeviceActionContext {
  userId: string;
  /** Coarse network of the request, for the audit log (coarseNetwork). */
  network: string | null;
}

export async function listMatrixDevices(
  db: Db,
  args: { userId: string },
  overrides: BridgeOverrides = {},
): Promise<ServiceResult<MatrixDevicesResponse>> {
  const b = bridge(db, overrides);
  if (!b) return UNAVAILABLE();
  const account = await activeAccountOf(b, args.userId);
  if (!account.ok) return account;
  const listed = await b.homeserver.listDeviceDetails(matrixUserId(account.data.localpart, account.data.server_name));
  if (!listed.ok) return homeserverFailure("list_devices", listed.failure);
  return ok({
    devices: listed.data.map((device) => ({
      device_id: device.deviceId,
      display_name: device.displayName,
      last_seen_at: device.lastSeenTs === null ? null : new Date(device.lastSeenTs).toISOString(),
    })),
  });
}

export async function removeMatrixDevice(
  db: Db,
  args: DeviceActionContext & { deviceId: string },
  overrides: BridgeOverrides = {},
): Promise<ServiceResult<null>> {
  const b = bridge(db, overrides);
  if (!b) return UNAVAILABLE();
  if (!DEVICE_ID.test(args.deviceId)) return failure("validation", "That is not a device id.", "invalid_device_id");
  const cooled = await credentialCooldown(b, args.userId);
  if (!cooled.ok) return cooled;
  const account = await activeAccountOf(b, args.userId);
  if (!account.ok) return account;
  const userId = matrixUserId(account.data.localpart, account.data.server_name);
  const listed = await b.homeserver.listDevices(userId);
  if (!listed.ok) return homeserverFailure("list_devices", listed.failure);
  if (!listed.data.includes(args.deviceId)) {
    return failure("not_found", "That device is not signed in to your chat account.", "chat_device_not_found");
  }
  const deleted = await b.homeserver.deleteDevices(userId, [args.deviceId]);
  if (!deleted.ok) return homeserverFailure("delete_devices", deleted.failure);
  await b.audit({
    userId: args.userId,
    action: "chat.device.removed",
    surface: "chat",
    detail: { matrix_account_id: account.data.id, devices_removed: 1, network: args.network },
  });
  return ok(null);
}

export async function removeAllMatrixDevices(
  db: Db,
  args: DeviceActionContext,
  overrides: BridgeOverrides = {},
): Promise<ServiceResult<MatrixDevicesRemovedResponse>> {
  const b = bridge(db, overrides);
  if (!b) return UNAVAILABLE();
  const cooled = await credentialCooldown(b, args.userId);
  if (!cooled.ok) return cooled;
  const account = await activeAccountOf(b, args.userId);
  if (!account.ok) return account;
  const userId = matrixUserId(account.data.localpart, account.data.server_name);
  const removed = await deleteEveryDevice(b.homeserver, userId);
  if (!removed.ok) return homeserverFailure(removed.step, removed.failure);
  await b.audit({
    userId: args.userId,
    action: "chat.devices.removed_all",
    surface: "chat",
    detail: { matrix_account_id: account.data.id, devices_removed: removed.count, network: args.network },
  });
  return ok({ removed: removed.count });
}

/**
 * Delete every device of `userId`, listing again afterwards in case one
 * signed in meanwhile (a few rounds at most). Synapse's admin device deletion
 * also revokes each device's access and refresh tokens and deletes its device
 * keys (shown on the harness). `missing` when the account does not exist.
 */
export async function deleteEveryDevice(
  homeserver: HomeserverAdmin,
  userId: string,
): Promise<
  | { ok: true; count: number; missing: boolean }
  | { ok: false; step: "list_devices" | "delete_devices"; failure: HomeserverFailure }
> {
  let count = 0;
  for (let round = 0; round < 3; round += 1) {
    const listed = await homeserver.listDevices(userId);
    if (!listed.ok) {
      if (listed.failure.kind === "not_found" && round === 0) return { ok: true, count: 0, missing: true };
      return { ok: false, step: "list_devices", failure: listed.failure };
    }
    if (listed.data.length === 0) return { ok: true, count, missing: false };
    const deleted = await homeserver.deleteDevices(userId, listed.data);
    if (!deleted.ok) return { ok: false, step: "delete_devices", failure: deleted.failure };
    count += listed.data.length;
  }
  return { ok: true, count, missing: false };
}
