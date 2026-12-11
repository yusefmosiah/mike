// Provisioning: make sure the signed-in person has exactly one Matrix account
// on this install's home, created by the bridge with the bridge's chosen
// properties, before any login token is minted for it.
//
// The state machine (public.matrix_accounts.state):
//
//   (no row) --insert--> provisioning --register + logout--> active
//                             |   \--found a foreign account--> conflict
//                             \--homeserver failed: lease released, stays provisioning
//
// 1. No row: insert one in `provisioning` with a fresh random localpart (and,
//    under the identity-reset default, the encrypted re-authentication
//    password, so every later attempt registers with the SAME password). The
//    unique index (owner_user_id, server_name) admits one row; a request that
//    loses the insert race re-reads the winner's row.
// 2. `provisioning`: take the lease (a compare-and-set on state, attempt
//    counter and lease expiry), so one request registers at a time; others
//    wait briefly for the row to become active, then answer "busy".
// 3. Register through the shared-secret API: not an admin, the random
//    re-authentication-only password. Then log out the device registration
//    always creates (admin device deletion if the logout fails).
// 4. Mark the row `active` (compare-and-set again).
//
// Crash between "registered on the homeserver" and "recorded active": the row
// stays `provisioning` with its localpart; when the lease runs out the next
// request registers again and gets M_USER_IN_USE. The bridge then adopts the
// account ONLY if it can only be the one its own earlier attempt created:
// not an admin, not deactivated, erased, locked, shadow-banned, a guest, an
// application-service or typed user; created no earlier than the row (the
// localpart is random and known to no one before the row existed); and with
// at most one device (the registration device), which it deletes. Anything
// else is a localpart collision with an account the bridge did not create -
// most likely an account made by token login, which Synapse performs for any
// unknown name, or an admin - and the row goes to `conflict`: refused, never
// adopted, logged as an alert, and no token is ever minted for it. An
// operator resolves it (docs/matrix-identity.md).
//
// Residual, stated plainly: someone who can read this database AND holds the
// login signing key could create the account under a reserved localpart in
// the window before registration; that party is already the operator
// (design §3.3).
import crypto from "node:crypto";
import { safeError } from "../../lib/safeError";
import type { IdentityResetMode } from "../../lib/matrixIdentityConfig";
import {
  describeHomeserverFailure,
  type HomeserverAdmin,
  type HomeserverFailure,
  type HomeserverUser,
} from "./matrixIdentity.homeserver";
import { openReauthSecret, sealReauthSecret, type SealedSecret, type SecretBinding } from "./matrixIdentity.secrets";
import {
  matrixUserId,
  newPersonLocalpart,
  newReauthPassword,
  type MatrixAccountRow,
} from "./matrixIdentity.shared";
import type { AccountStore } from "./matrixIdentity.store";

export type ProvisionFailure =
  | { kind: "busy" }
  | { kind: "homeserver"; failure: HomeserverFailure }
  | { kind: "conflict" }
  | { kind: "closed" }
  | { kind: "error"; error: unknown };

export type ProvisionResult = { ok: true; data: MatrixAccountRow } | { ok: false; failure: ProvisionFailure };

export interface ProvisionDeps {
  store: AccountStore;
  homeserver: HomeserverAdmin;
  serverName: string;
  identityReset: IdentityResetMode;
  reauthEncryptionSecret: string | null;
  /** How long one provisioning attempt may hold the row. */
  leaseMs: number;
  /** How long a request that finds another one provisioning waits for it. */
  waitMs?: number;
  now?: () => Date;
  sleep?: (ms: number) => Promise<void>;
  newId?: () => string;
  newLocalpart?: () => string;
  newPassword?: () => string;
  log?: (message: string, fields: Record<string, unknown>) => void;
}

/** Tolerated difference between this database's clock and the homeserver's. */
export const CLOCK_SKEW_MS = 5_000;
const MAX_ROUNDS = 6;
const POLL_MS = 200;

const defaultLog = (message: string, fields: Record<string, unknown>) =>
  console.error(`[matrix-identity] ${message}`, fields);

function binding(row: Pick<MatrixAccountRow, "id" | "owner_user_id" | "server_name" | "localpart">): SecretBinding {
  return { accountId: row.id, ownerUserId: row.owner_user_id, serverName: row.server_name, localpart: row.localpart };
}

/** Could this existing account only be the one an earlier attempt of ours registered? */
export function adoptableAfterInterruptedAttempt(user: HomeserverUser, row: Pick<MatrixAccountRow, "created_at">): boolean {
  if (user.admin || user.deactivated || user.erased || user.locked || user.shadowBanned || user.isGuest) return false;
  if (user.appserviceId !== null || user.userType !== null) return false;
  if (user.creationTimeMs === null) return false;
  const rowCreated = Date.parse(row.created_at);
  if (!Number.isFinite(rowCreated)) return false;
  return user.creationTimeMs >= rowCreated - CLOCK_SKEW_MS;
}

export async function ensureAccount(deps: ProvisionDeps, ownerUserId: string): Promise<ProvisionResult> {
  const now = deps.now ?? (() => new Date());
  const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));
  const log = deps.log ?? defaultLog;
  const waitMs = deps.waitMs ?? 5_000;
  const { store, homeserver, serverName } = deps;
  const keepSecret = deps.identityReset === "allowed" && Boolean(deps.reauthEncryptionSecret);
  let waited = 0;

  for (let round = 0; round < MAX_ROUNDS; round += 1) {
    const found = await store.findPerson(ownerUserId, serverName);
    if (!found.ok) return { ok: false, failure: { kind: "error", error: found.error } };
    let row = found.data;

    if (!row) {
      const id = (deps.newId ?? crypto.randomUUID)();
      const localpart = (deps.newLocalpart ?? newPersonLocalpart)();
      const sealed: SealedSecret | null = keepSecret
        ? sealReauthSecret(
            deps.reauthEncryptionSecret!,
            (deps.newPassword ?? newReauthPassword)(),
            binding({ id, owner_user_id: ownerUserId, server_name: serverName, localpart }),
          )
        : null;
      const inserted = await store.insertProvisioning({ id, ownerUserId, serverName, localpart, sealed });
      if (!inserted.ok) return { ok: false, failure: { kind: "error", error: inserted.error } };
      // A concurrent first request won the insert (or, vanishingly rarely,
      // the random localpart was taken): read again and go on from there.
      if (inserted.data === "duplicate") continue;
      row = inserted.data;
    }

    if (row.state === "active") return { ok: true, data: row };
    if (row.state === "conflict") return { ok: false, failure: { kind: "conflict" } };
    if (row.state === "deactivating" || row.state === "deactivated") return { ok: false, failure: { kind: "closed" } };

    const started = now();
    const claimed = await store.claimLease(row, started, new Date(started.getTime() + deps.leaseMs));
    if (!claimed.ok) return { ok: false, failure: { kind: "error", error: claimed.error } };
    if (!claimed.data) {
      // Another request holds the lease: give it a moment to finish.
      if (waited >= waitMs) return { ok: false, failure: { kind: "busy" } };
      await sleep(POLL_MS);
      waited += POLL_MS;
      round -= 1; // waiting is not a retry
      continue;
    }
    const outcome = await attempt(deps, claimed.data, keepSecret, now, log);
    if (outcome === "retry") continue;
    return outcome;
  }
  return { ok: false, failure: { kind: "busy" } };
}

async function attempt(
  deps: ProvisionDeps,
  row: MatrixAccountRow,
  keepSecret: boolean,
  now: () => Date,
  log: (message: string, fields: Record<string, unknown>) => void,
): Promise<ProvisionResult | "retry"> {
  const { store, homeserver } = deps;
  const attempts = row.provisioning_attempts;
  const userId = matrixUserId(row.localpart, row.server_name);
  const ids = { account_id: row.id, attempt: attempts };

  const giveBack = async (failure: ProvisionFailure): Promise<ProvisionResult> => {
    const released = await store.releaseLease(row.id, attempts, now());
    if (!released.ok) log("could not release the provisioning lease", { ...ids, ...safeError(released.error) });
    return { ok: false, failure };
  };
  const homeserverDown = (failure: HomeserverFailure, step: string) => {
    log("homeserver call failed during provisioning", { ...ids, step, ...describeHomeserverFailure(failure) });
    return giveBack({ kind: "homeserver", failure });
  };

  // The password this attempt registers with. Under the reset default it is
  // the one sealed into the row at insert, so a retry after a crash uses the
  // same one; in no-reset mode it is fresh and dropped when this returns.
  let password: string | null = null;
  // Whether the row's stored secret is the password EVERY attempt used. A
  // row inserted without one (no-reset mode, later switched) cannot vouch for
  // an account an earlier attempt registered.
  let storedSecretIsAuthoritative = false;
  if (keepSecret) {
    password = openReauthSecret(deps.reauthEncryptionSecret!, row, binding(row));
    if (password !== null) {
      storedSecretIsAuthoritative = true;
    } else if (row.reauth_secret_ciphertext) {
      // Present but unreadable: the encryption secret changed. Do not
      // overwrite it and do not register with something else.
      log("stored re-authentication secret does not decrypt", ids);
      return giveBack({ kind: "error", error: new Error("re-authentication secret does not decrypt") });
    } else {
      password = (deps.newPassword ?? newReauthPassword)();
      const stored = await store.storeSecret(
        row.id,
        attempts,
        sealReauthSecret(deps.reauthEncryptionSecret!, password, binding(row)),
        now(),
      );
      if (!stored.ok) return giveBack({ kind: "error", error: stored.error });
      if (!stored.data) return "retry";
      storedSecretIsAuthoritative = attempts <= 1;
    }
  } else {
    password = (deps.newPassword ?? newReauthPassword)();
  }

  const registered = await homeserver.registerUser({ localpart: row.localpart, password });
  password = null;

  if (registered.ok) {
    if (registered.data.userId !== userId) {
      log("registration answered for another user id", ids);
      return giveBack({ kind: "homeserver", failure: { kind: "invalid_response" } });
    }
    // Registration always creates a device and a token; neither may linger.
    const loggedOut = await homeserver.logout(registered.data.accessToken);
    if (!loggedOut.ok) {
      const deleted = await homeserver.deleteDevices(userId, [registered.data.deviceId]);
      if (!deleted.ok) return homeserverDown(deleted.failure, "delete_registration_device");
    }
    return activate(store, row, !keepSecret, now);
  }

  if (registered.failure.kind !== "user_in_use") return homeserverDown(registered.failure, "register");

  // The localpart is taken. Ours from an interrupted attempt, or not?
  const existing = await homeserver.getUser(userId);
  if (!existing.ok) return homeserverDown(existing.failure, "lookup_user");
  let adoptable = adoptableAfterInterruptedAttempt(existing.data, row);
  let devices: string[] = [];
  if (adoptable) {
    const listed = await homeserver.listDevices(userId);
    if (!listed.ok) return homeserverDown(listed.failure, "list_devices");
    devices = listed.data;
    // Ours has at most the registration device; another one means someone signed in.
    adoptable = devices.length <= 1;
  }
  if (!adoptable) {
    const marked = await store.markConflict(row.id, attempts, now());
    if (!marked.ok) return giveBack({ kind: "error", error: marked.error });
    if (!marked.data) return "retry";
    // ALERT: ids only. An operator must look before anything else happens.
    log("ALERT localpart collision: the homeserver already has an account the bridge did not create; refused, not adopted", {
      ...ids,
      owner_user_id: row.owner_user_id,
    });
    return { ok: false, failure: { kind: "conflict" } };
  }
  const deleted = await homeserver.deleteDevices(userId, devices);
  if (!deleted.ok) return homeserverDown(deleted.failure, "delete_registration_device");
  log("recovered an interrupted provisioning attempt", ids);
  return activate(store, row, !keepSecret || !storedSecretIsAuthoritative, now);
}

async function activate(
  store: AccountStore,
  row: MatrixAccountRow,
  clearSecret: boolean,
  now: () => Date,
): Promise<ProvisionResult | "retry"> {
  const active = await store.markActive(row.id, row.provisioning_attempts, clearSecret, now());
  if (!active.ok) return { ok: false, failure: { kind: "error", error: active.error } };
  return active.data ? { ok: true, data: active.data } : "retry";
}
