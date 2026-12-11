// Test doubles for the bridge: an AccountStore that keeps the table's
// unique keys and compare-and-set rules in memory, and a homeserver that
// behaves like Synapse's shared-secret registration and admin routes.
import type { HomeserverAdmin, HomeserverFailure, HomeserverResult, HomeserverUser } from "../matrixIdentity.homeserver";
import type { MatrixAccountRow } from "../matrixIdentity.shared";
import type { AccountStore, NewAccount, StoreResult } from "../matrixIdentity.store";

export function memoryAccountStore(seed: MatrixAccountRow[] = [], clock: () => Date = () => new Date()) {
  const rows: MatrixAccountRow[] = seed.map((row) => ({ ...row }));
  const copy = (row: MatrixAccountRow) => ({ ...row });
  let failNext: string | null = null;
  const fail = (op: string): StoreResult<never> | null => {
    if (failNext !== op) return null;
    failNext = null;
    return { ok: false, error: { code: "XX000", message: "injected store failure" } };
  };
  const guarded = (id: string, attempts: number, patch: Partial<MatrixAccountRow>): MatrixAccountRow | null => {
    const row = rows.find((r) => r.id === id && r.state === "provisioning" && r.provisioning_attempts === attempts);
    if (!row) return null;
    Object.assign(row, patch);
    return copy(row);
  };

  const store: AccountStore = {
    async findPerson(ownerUserId, serverName) {
      const injected = fail("findPerson");
      if (injected) return injected;
      const row = rows.find((r) => r.owner_user_id === ownerUserId && r.server_name === serverName && r.kind === "person");
      return { ok: true, data: row ? copy(row) : null };
    },
    async insertProvisioning(account: NewAccount) {
      const injected = fail("insertProvisioning");
      if (injected) return injected;
      const taken = rows.some(
        (r) =>
          (r.kind === "person" && r.owner_user_id === account.ownerUserId && r.server_name === account.serverName) ||
          (r.server_name === account.serverName && r.localpart === account.localpart),
      );
      if (taken) return { ok: true, data: "duplicate" as const };
      const now = clock().toISOString();
      const row: MatrixAccountRow = {
        id: account.id,
        kind: "person",
        owner_user_id: account.ownerUserId,
        server_name: account.serverName,
        localpart: account.localpart,
        state: "provisioning",
        reauth_secret_ciphertext: account.sealed?.reauth_secret_ciphertext ?? null,
        reauth_secret_iv: account.sealed?.reauth_secret_iv ?? null,
        reauth_secret_tag: account.sealed?.reauth_secret_tag ?? null,
        provisioning_attempts: 0,
        provisioning_lease_until: null,
        created_at: now,
        updated_at: now,
        provisioned_at: null,
        conflict_detected_at: null,
        deactivation_requested_at: null,
        deactivated_at: null,
      };
      rows.push(row);
      return { ok: true, data: copy(row) };
    },
    async claimLease(read, now, leaseUntil) {
      const injected = fail("claimLease");
      if (injected) return injected;
      const row = rows.find(
        (r) =>
          r.id === read.id &&
          r.state === "provisioning" &&
          r.provisioning_attempts === read.provisioning_attempts &&
          (r.provisioning_lease_until === null || Date.parse(r.provisioning_lease_until) < now.getTime()),
      );
      if (!row) return { ok: true, data: null };
      row.provisioning_lease_until = leaseUntil.toISOString();
      row.provisioning_attempts += 1;
      row.updated_at = now.toISOString();
      return { ok: true, data: copy(row) };
    },
    async storeSecret(id, attempts, sealed, now) {
      return { ok: true, data: guarded(id, attempts, { ...sealed, updated_at: now.toISOString() }) };
    },
    async markActive(id, attempts, clearSecret, now) {
      const injected = fail("markActive");
      if (injected) return injected;
      return {
        ok: true,
        data: guarded(id, attempts, {
          state: "active",
          provisioning_lease_until: null,
          provisioned_at: now.toISOString(),
          updated_at: now.toISOString(),
          ...(clearSecret ? { reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null } : {}),
        }),
      };
    },
    async markConflict(id, attempts, now) {
      return {
        ok: true,
        data: guarded(id, attempts, {
          state: "conflict",
          provisioning_lease_until: null,
          conflict_detected_at: now.toISOString(),
          updated_at: now.toISOString(),
        }),
      };
    },
    async releaseLease(id, attempts, now) {
      guarded(id, attempts, { provisioning_lease_until: null, updated_at: now.toISOString() });
      return { ok: true, data: null };
    },
  };
  return {
    store,
    rows: () => rows.map(copy),
    failNext(op: "findPerson" | "insertProvisioning" | "claimLease" | "markActive") {
      failNext = op;
    },
  };
}

export interface FakeAccount {
  password: string;
  admin: boolean;
  creationTimeMs: number;
  devices: string[];
  deactivated?: boolean;
  suspended?: boolean;
  /** Devices that have uploaded device keys. */
  deviceKeys?: string[];
  /** Whether a cross-signing identity is published. */
  crossSigning?: boolean;
}

/** A homeserver whose accounts live in a map; every call is recorded. */
export function fakeHomeserver(serverName: string, clock: () => number = () => Date.now()) {
  const accounts = new Map<string, FakeAccount>();
  const tokens = new Map<string, { userId: string; deviceId: string }>();
  const calls: Array<{ op: string; args: unknown }> = [];
  const failures = new Map<string, HomeserverFailure>();
  let seq = 0;
  /** Runs after registration succeeds on the homeserver and before the answer leaves: a crash point. */
  let afterRegister: (() => Promise<void>) | null = null;

  const failed = (op: string): { ok: false; failure: HomeserverFailure } | null => {
    const failure = failures.get(op);
    if (!failure) return null;
    failures.delete(op);
    return { ok: false, failure };
  };

  const homeserver: HomeserverAdmin = {
    async registerUser({ localpart, password }) {
      calls.push({ op: "registerUser", args: { localpart } });
      const injected = failed("registerUser");
      if (injected) return injected;
      const userId = `@${localpart}:${serverName}`;
      if (accounts.has(userId)) return { ok: false, failure: { kind: "user_in_use" } };
      const deviceId = `REG${(seq += 1)}`;
      accounts.set(userId, { password, admin: false, creationTimeMs: clock(), devices: [deviceId] });
      const accessToken = `syt_reg_${seq}`;
      tokens.set(accessToken, { userId, deviceId });
      if (afterRegister) await afterRegister();
      return { ok: true, data: { userId, accessToken, deviceId } };
    },
    async logout(accessToken) {
      calls.push({ op: "logout", args: {} });
      const injected = failed("logout");
      if (injected) return injected;
      const session = tokens.get(accessToken);
      if (!session) return { ok: false, failure: { kind: "rejected", status: 401, errcode: "M_UNKNOWN_TOKEN" } };
      tokens.delete(accessToken);
      const account = accounts.get(session.userId)!;
      account.devices = account.devices.filter((d) => d !== session.deviceId);
      return { ok: true, data: null };
    },
    async getUser(userId): Promise<HomeserverResult<HomeserverUser>> {
      calls.push({ op: "getUser", args: { userId } });
      const injected = failed("getUser");
      if (injected) return injected;
      const account = accounts.get(userId);
      if (!account) return { ok: false, failure: { kind: "not_found" } };
      return {
        ok: true,
        data: {
          admin: account.admin,
          deactivated: account.deactivated ?? false,
          erased: false,
          locked: false,
          suspended: account.suspended ?? false,
          shadowBanned: false,
          isGuest: false,
          appserviceId: null,
          userType: null,
          creationTimeMs: account.creationTimeMs,
        },
      };
    },
    async listDevices(userId) {
      calls.push({ op: "listDevices", args: { userId } });
      const injected = failed("listDevices");
      if (injected) return injected;
      const account = accounts.get(userId);
      return account ? { ok: true, data: [...account.devices] } : { ok: false, failure: { kind: "not_found" } };
    },
    async deleteDevices(userId, deviceIds) {
      calls.push({ op: "deleteDevices", args: { userId, deviceIds } });
      const injected = failed("deleteDevices");
      if (injected) return injected;
      const account = accounts.get(userId);
      if (account) {
        // As Synapse does: the devices' tokens and device keys go with them.
        account.devices = account.devices.filter((d) => !deviceIds.includes(d));
        account.deviceKeys = (account.deviceKeys ?? []).filter((d) => !deviceIds.includes(d));
        for (const [token, session] of tokens) {
          if (session.userId === userId && deviceIds.includes(session.deviceId)) tokens.delete(token);
        }
      }
      return { ok: true, data: null };
    },
    async queryKeys(userId) {
      calls.push({ op: "queryKeys", args: { userId } });
      const injected = failed("queryKeys");
      if (injected) return injected;
      const account = accounts.get(userId);
      return {
        ok: true,
        data: { deviceKeyCount: account?.deviceKeys?.length ?? 0, crossSigning: account?.crossSigning ?? false },
      };
    },
  };

  return {
    homeserver,
    accounts,
    calls,
    count: (op: string) => calls.filter((c) => c.op === op).length,
    failNext(op: string, failure: HomeserverFailure) {
      failures.set(op, failure);
    },
    onAfterRegister(hook: (() => Promise<void>) | null) {
      afterRegister = hook;
    },
  };
}
