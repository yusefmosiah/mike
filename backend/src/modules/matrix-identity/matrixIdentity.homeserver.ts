// A small client for the homeserver calls the bridge makes with its own
// credentials: shared-secret registration, logging out the device that
// registration creates, and the admin lookups provisioning needs.
//
// Rules it keeps:
// - Every request has a deadline (AbortSignal.timeout).
// - A failure is a typed value: never the homeserver's `error` text, never a
//   response body, never a URL with a secret in it. A Matrix `errcode` is
//   kept only when it has the M_UPPER_CASE shape (a code, like a SQLSTATE),
//   for decisions and logs; it is never sent to a browser.
// - It never uses the admin "log in as user" route
//   (`POST /_synapse/admin/v1/users/<id>/login`). That token has no device,
//   outlives the user's own logout and even deactivation with erase, and the
//   bridge must never hold one for a person. There is deliberately no method
//   for it.
// - It lives in this module, not lib/: no other module calls the homeserver.
import crypto from "node:crypto";

export type HomeserverFailure =
  | { kind: "user_in_use" }
  | { kind: "not_found" }
  | { kind: "rejected"; status: number; errcode: string | null }
  | { kind: "server_error"; status: number }
  | { kind: "unreachable"; reason: "timeout" | "network" }
  | { kind: "invalid_response" };

export type HomeserverResult<T> = { ok: true; data: T } | { ok: false; failure: HomeserverFailure };

export interface RegisteredUser {
  userId: string;
  accessToken: string;
  deviceId: string;
}

/** What provisioning reads of an existing account (Synapse admin API v2 user). */
export interface HomeserverUser {
  admin: boolean;
  deactivated: boolean;
  erased: boolean;
  locked: boolean;
  suspended: boolean;
  shadowBanned: boolean;
  isGuest: boolean;
  appserviceId: string | null;
  userType: string | null;
  /** Creation time in milliseconds since the epoch, or null when not reported. */
  creationTimeMs: number | null;
}

/** What the homeserver publishes of an account's end-to-end keys. */
export interface PublishedKeys {
  /** Devices with uploaded device keys. */
  deviceKeyCount: number;
  /** Whether any cross-signing key (master, self-signing, user-signing) is published. */
  crossSigning: boolean;
}

export interface HomeserverAdmin {
  /** Shared-secret registration of a non-admin account with a re-authentication-only password. */
  registerUser(args: { localpart: string; password: string }): Promise<HomeserverResult<RegisteredUser>>;
  /** Log out (and so delete) the device behind `accessToken`. */
  logout(accessToken: string): Promise<HomeserverResult<null>>;
  getUser(userId: string): Promise<HomeserverResult<HomeserverUser>>;
  listDevices(userId: string): Promise<HomeserverResult<string[]>>;
  deleteDevices(userId: string, deviceIds: string[]): Promise<HomeserverResult<null>>;
  /** The account's published keys, read with the admin service account's own token (`/keys/query`). */
  queryKeys(userId: string): Promise<HomeserverResult<PublishedKeys>>;
}

export interface HomeserverAdminOptions {
  /** How this process reaches the homeserver; never a browser-facing URL. */
  baseUrl: string;
  registrationSharedSecret: string;
  adminAccessToken: string;
  timeoutMs: number;
  fetchImpl?: typeof fetch;
}

const ERRCODE = /^M_[A-Z_]{1,64}$/;

type Json = Record<string, unknown>;

/**
 * The MAC Synapse and Tuwunel check on shared-secret registration:
 * HMAC-SHA1 over nonce, username, password and "admin"/"notadmin", each
 * separated by a NUL byte (the same construction as infra/matrix-local/add-user.sh).
 */
export function registrationMac(args: {
  sharedSecret: string;
  nonce: string;
  username: string;
  password: string;
  admin: boolean;
}): string {
  return crypto
    .createHmac("sha1", args.sharedSecret)
    .update(`${args.nonce}\0${args.username}\0${args.password}\0${args.admin ? "admin" : "notadmin"}`, "utf8")
    .digest("hex");
}

function asObject(value: unknown): Json | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Json) : null;
}

export function createHomeserverAdmin(options: HomeserverAdminOptions): HomeserverAdmin {
  const base = options.baseUrl.replace(/\/+$/, "");
  const doFetch = options.fetchImpl ?? fetch;

  async function call(
    method: "GET" | "POST",
    path: string,
    { body, bearer }: { body?: Json; bearer?: string } = {},
  ): Promise<HomeserverResult<Json>> {
    let response: Response;
    try {
      response = await doFetch(`${base}${path}`, {
        method,
        headers: {
          accept: "application/json",
          ...(body ? { "content-type": "application/json" } : {}),
          ...(bearer ? { authorization: `Bearer ${bearer}` } : {}),
        },
        body: body ? JSON.stringify(body) : undefined,
        redirect: "error",
        signal: AbortSignal.timeout(options.timeoutMs),
      });
    } catch (error) {
      const name = (error as { name?: unknown } | null)?.name;
      return {
        ok: false,
        failure: { kind: "unreachable", reason: name === "TimeoutError" || name === "AbortError" ? "timeout" : "network" },
      };
    }
    let parsed: Json | null = null;
    try {
      parsed = asObject(await response.json());
    } catch {
      parsed = null;
    }
    if (response.ok) {
      return parsed ? { ok: true, data: parsed } : { ok: false, failure: { kind: "invalid_response" } };
    }
    const errcode = typeof parsed?.errcode === "string" && ERRCODE.test(parsed.errcode) ? parsed.errcode : null;
    if (errcode === "M_USER_IN_USE") return { ok: false, failure: { kind: "user_in_use" } };
    if (response.status === 404 && (errcode === "M_NOT_FOUND" || errcode === null)) {
      return { ok: false, failure: { kind: "not_found" } };
    }
    if (response.status >= 500) return { ok: false, failure: { kind: "server_error", status: response.status } };
    return { ok: false, failure: { kind: "rejected", status: response.status, errcode } };
  }

  const admin = { bearer: options.adminAccessToken };
  const userPath = (userId: string) => encodeURIComponent(userId);

  return {
    async registerUser({ localpart, password }) {
      const nonceResult = await call("GET", "/_synapse/admin/v1/register");
      if (!nonceResult.ok) return nonceResult;
      const nonce = nonceResult.data.nonce;
      if (typeof nonce !== "string" || !nonce) return { ok: false, failure: { kind: "invalid_response" } };
      const result = await call("POST", "/_synapse/admin/v1/register", {
        body: {
          nonce,
          username: localpart,
          password,
          admin: false,
          mac: registrationMac({
            sharedSecret: options.registrationSharedSecret,
            nonce,
            username: localpart,
            password,
            admin: false,
          }),
        },
      });
      if (!result.ok) return result;
      const { user_id: userId, access_token: accessToken, device_id: deviceId } = result.data;
      if (typeof userId !== "string" || typeof accessToken !== "string" || typeof deviceId !== "string") {
        return { ok: false, failure: { kind: "invalid_response" } };
      }
      return { ok: true, data: { userId, accessToken, deviceId } };
    },

    async logout(accessToken) {
      const result = await call("POST", "/_matrix/client/v3/logout", { body: {}, bearer: accessToken });
      return result.ok ? { ok: true, data: null } : result;
    },

    async getUser(userId) {
      const result = await call("GET", `/_synapse/admin/v2/users/${userPath(userId)}`, admin);
      if (!result.ok) return result;
      const data = result.data;
      const creation = typeof data.creation_ts === "number" && Number.isFinite(data.creation_ts) ? data.creation_ts : null;
      return {
        ok: true,
        data: {
          admin: data.admin === true || data.admin === 1,
          deactivated: data.deactivated === true || data.deactivated === 1,
          erased: data.erased === true,
          locked: data.locked === true,
          suspended: data.suspended === true,
          shadowBanned: data.shadow_banned === true || data.shadow_banned === 1,
          isGuest: data.is_guest === true || data.is_guest === 1,
          appserviceId: typeof data.appservice_id === "string" ? data.appservice_id : null,
          userType: typeof data.user_type === "string" ? data.user_type : null,
          // Synapse stores and reports seconds; accept milliseconds too.
          creationTimeMs: creation === null ? null : creation < 1e11 ? creation * 1000 : creation,
        },
      };
    },

    async listDevices(userId) {
      const result = await call("GET", `/_synapse/admin/v2/users/${userPath(userId)}/devices`, admin);
      if (!result.ok) return result;
      const devices = result.data.devices;
      if (!Array.isArray(devices)) return { ok: false, failure: { kind: "invalid_response" } };
      const ids = devices.map((device) => asObject(device)?.device_id);
      if (!ids.every((id): id is string => typeof id === "string")) {
        return { ok: false, failure: { kind: "invalid_response" } };
      }
      return { ok: true, data: ids };
    },

    async deleteDevices(userId, deviceIds) {
      if (deviceIds.length === 0) return { ok: true, data: null };
      const result = await call("POST", `/_synapse/admin/v2/users/${userPath(userId)}/delete_devices`, {
        ...admin,
        body: { devices: deviceIds },
      });
      return result.ok ? { ok: true, data: null } : result;
    },

    async queryKeys(userId) {
      const result = await call("POST", "/_matrix/client/v3/keys/query", {
        ...admin,
        body: { device_keys: { [userId]: [] } },
      });
      if (!result.ok) return result;
      const section = (name: string) => asObject(result.data[name]);
      const devices = asObject(section("device_keys")?.[userId]);
      if (!section("device_keys")) return { ok: false, failure: { kind: "invalid_response" } };
      const crossSigning = ["master_keys", "self_signing_keys", "user_signing_keys"].some(
        (name) => asObject(section(name)?.[userId]) !== null,
      );
      return { ok: true, data: { deviceKeyCount: devices ? Object.keys(devices).length : 0, crossSigning } };
    },
  };
}

/** The loggable shape of a failure: kind, status and code only. */
export function describeHomeserverFailure(failure: HomeserverFailure): Record<string, string | number> {
  const out: Record<string, string | number> = { kind: failure.kind };
  if ("status" in failure) out.status = failure.status;
  if ("errcode" in failure && failure.errcode) out.errcode = failure.errcode;
  if ("reason" in failure) out.reason = failure.reason;
  return out;
}
