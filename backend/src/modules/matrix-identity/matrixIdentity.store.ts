// Data access for public.matrix_accounts. Every write that moves the
// provisioning state machine is a compare-and-set on the row's current
// state (and, for the lease, its attempt counter), so two requests racing
// over one row cannot both register or both activate. The unique index on
// (owner_user_id, server_name) makes "one person account per person per
// home" a database fact, not a check in code.
import type { Db } from "../../lib/db";
import {
  MATRIX_ACCOUNTS_TABLE,
  MATRIX_ACCOUNT_COLUMNS,
  type MatrixAccountRow,
} from "./matrixIdentity.shared";
import type { SealedResetSession, SealedSecret } from "./matrixIdentity.secrets";

export type StoreResult<T> = { ok: true; data: T } | { ok: false; error: unknown };

export interface NewAccount {
  id: string;
  ownerUserId: string;
  serverName: string;
  localpart: string;
  sealed: SealedSecret | null;
}

export interface AccountStore {
  findPerson(ownerUserId: string, serverName: string): Promise<StoreResult<MatrixAccountRow | null>>;
  /** Insert a `provisioning` row; `duplicate` when a unique key already holds it. */
  insertProvisioning(account: NewAccount): Promise<StoreResult<MatrixAccountRow | "duplicate">>;
  /**
   * Take the provisioning lease: only while the row is still `provisioning`,
   * its attempt counter is what the caller read, and no unexpired lease is
   * held. Null when another request got there first.
   */
  claimLease(row: MatrixAccountRow, now: Date, leaseUntil: Date): Promise<StoreResult<MatrixAccountRow | null>>;
  /** Store a re-authentication secret on a `provisioning` row the caller holds the lease on. */
  storeSecret(id: string, attempts: number, sealed: SealedSecret, now: Date): Promise<StoreResult<MatrixAccountRow | null>>;
  /** provisioning -> active (clearing the secret in no-reset mode). */
  markActive(id: string, attempts: number, clearSecret: boolean, now: Date): Promise<StoreResult<MatrixAccountRow | null>>;
  /** provisioning -> conflict: the localpart is held by an account the bridge did not create. */
  markConflict(id: string, attempts: number, now: Date): Promise<StoreResult<MatrixAccountRow | null>>;
  /** Give the lease back after a failed attempt, so the next request can retry at once. */
  releaseLease(id: string, attempts: number, now: Date): Promise<StoreResult<null>>;
  /** Active person accounts on `serverName` among `ownerUserIds` (colleague lookup). */
  findActiveForOwners(ownerUserIds: string[], serverName: string): Promise<StoreResult<MatrixAccountRow[]>>;
  /** Every row the person owns, on any home (account deletion closes them all). */
  findAllForOwner(ownerUserId: string): Promise<StoreResult<MatrixAccountRow[]>>;
  /**
   * active, conflict or provisioning (with no unexpired lease) -> deactivating,
   * compare-and-set on what the caller read. Null when the row moved meanwhile.
   */
  beginDeactivation(row: MatrixAccountRow, now: Date): Promise<StoreResult<MatrixAccountRow | null>>;
  /** deactivating -> deactivated, dropping any stored re-authentication secret. */
  markDeactivated(id: string, now: Date): Promise<StoreResult<MatrixAccountRow | null>>;
  /**
   * Take one identity reset for an active person row and record its session
   * to close, in one locked step in database time
   * (public.matrix_take_identity_reset_slot): `taken`; `limited` when `max`
   * resets fall within the last `windowSeconds`; `pending` while a previous
   * reset's session is not closed yet; `not_active` when the row is not an
   * active person row.
   */
  takeResetSlot(
    id: string,
    sealed: SealedResetSession,
    limits: { max: number; windowSeconds: number; closeAfterSeconds: number },
  ): Promise<StoreResult<"taken" | "limited" | "pending" | "not_active">>;
  /** Forget a reset session once it is closed: compare-and-set on the sealed value the caller read. */
  clearResetSession(id: string, ciphertext: string): Promise<StoreResult<boolean>>;
  findById(id: string): Promise<StoreResult<MatrixAccountRow | null>>;
  /** The home's working reset sink (not a retired one), if it has one. */
  findSink(serverName: string): Promise<StoreResult<MatrixAccountRow | null>>;
  /** Insert the home's reset sink as `provisioning` with its sealed password; `duplicate` when it exists. */
  insertSink(sink: { id: string; serverName: string; localpart: string; sealed: SealedSecret }): Promise<StoreResult<MatrixAccountRow | "duplicate">>;
  /** The sink is registered: provisioning -> active. */
  markSinkActive(id: string, now: Date): Promise<StoreResult<MatrixAccountRow | null>>;
}

const UNIQUE_VIOLATION = "23505";

export function dbAccountStore(db: Db): AccountStore {
  const table = () => db.from(MATRIX_ACCOUNTS_TABLE);

  async function guardedUpdate(
    id: string,
    attempts: number,
    patch: Record<string, unknown>,
  ): Promise<StoreResult<MatrixAccountRow | null>> {
    const { data, error } = await table()
      .update(patch)
      .eq("id", id)
      .eq("state", "provisioning")
      .eq("provisioning_attempts", attempts)
      .select(MATRIX_ACCOUNT_COLUMNS)
      .maybeSingle();
    if (error) return { ok: false, error };
    return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
  }

  return {
    async findPerson(ownerUserId, serverName) {
      const { data, error } = await table()
        .select(MATRIX_ACCOUNT_COLUMNS)
        .eq("owner_user_id", ownerUserId)
        .eq("server_name", serverName)
        .eq("kind", "person")
        .maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
    },

    async insertProvisioning(account) {
      const { data, error } = await table()
        .insert({
          id: account.id,
          kind: "person",
          owner_user_id: account.ownerUserId,
          server_name: account.serverName,
          localpart: account.localpart,
          state: "provisioning",
          ...(account.sealed ?? {}),
        })
        .select(MATRIX_ACCOUNT_COLUMNS)
        .single();
      if (error) {
        if ((error as { code?: unknown }).code === UNIQUE_VIOLATION) return { ok: true, data: "duplicate" };
        return { ok: false, error };
      }
      return { ok: true, data: data as MatrixAccountRow };
    },

    async claimLease(row, now, leaseUntil) {
      const { data, error } = await table()
        .update({
          provisioning_lease_until: leaseUntil.toISOString(),
          provisioning_attempts: row.provisioning_attempts + 1,
          updated_at: now.toISOString(),
        })
        .eq("id", row.id)
        .eq("state", "provisioning")
        .eq("provisioning_attempts", row.provisioning_attempts)
        .or(`provisioning_lease_until.is.null,provisioning_lease_until.lt.${now.toISOString()}`)
        .select(MATRIX_ACCOUNT_COLUMNS)
        .maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
    },

    storeSecret(id, attempts, sealed, now) {
      return guardedUpdate(id, attempts, { ...sealed, updated_at: now.toISOString() });
    },

    markActive(id, attempts, clearSecret, now) {
      return guardedUpdate(id, attempts, {
        state: "active",
        provisioning_lease_until: null,
        provisioned_at: now.toISOString(),
        updated_at: now.toISOString(),
        ...(clearSecret
          ? { reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null }
          : {}),
      });
    },

    markConflict(id, attempts, now) {
      return guardedUpdate(id, attempts, {
        state: "conflict",
        provisioning_lease_until: null,
        conflict_detected_at: now.toISOString(),
        updated_at: now.toISOString(),
      });
    },

    async releaseLease(id, attempts, now) {
      const result = await guardedUpdate(id, attempts, {
        provisioning_lease_until: null,
        updated_at: now.toISOString(),
      });
      return result.ok ? { ok: true, data: null } : result;
    },

    async findActiveForOwners(ownerUserIds, serverName) {
      const out: MatrixAccountRow[] = [];
      for (let i = 0; i < ownerUserIds.length; i += 500) {
        const { data, error } = await table()
          .select(MATRIX_ACCOUNT_COLUMNS)
          .in("owner_user_id", ownerUserIds.slice(i, i + 500))
          .eq("server_name", serverName)
          .eq("kind", "person")
          .eq("state", "active");
        if (error) return { ok: false, error };
        out.push(...((data ?? []) as MatrixAccountRow[]));
      }
      return { ok: true, data: out };
    },

    async findAllForOwner(ownerUserId) {
      const { data, error } = await table().select(MATRIX_ACCOUNT_COLUMNS).eq("owner_user_id", ownerUserId);
      if (error) return { ok: false, error };
      return { ok: true, data: (data ?? []) as MatrixAccountRow[] };
    },

    async beginDeactivation(row, now) {
      if (row.state !== "active" && row.state !== "conflict" && row.state !== "provisioning") {
        return { ok: true, data: null };
      }
      let query = table()
        .update({
          state: "deactivating",
          provisioning_lease_until: null,
          deactivation_requested_at: now.toISOString(),
          updated_at: now.toISOString(),
        })
        .eq("id", row.id)
        .eq("state", row.state);
      if (row.state === "provisioning") {
        // Not while an attempt may still be registering: the lease must be
        // free, and nobody may have taken it since the caller read the row.
        query = query
          .eq("provisioning_attempts", row.provisioning_attempts)
          .or(`provisioning_lease_until.is.null,provisioning_lease_until.lt.${now.toISOString()}`);
      }
      const { data, error } = await query.select(MATRIX_ACCOUNT_COLUMNS).maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
    },

    async markDeactivated(id, now) {
      const { data, error } = await table()
        .update({
          state: "deactivated",
          deactivated_at: now.toISOString(),
          updated_at: now.toISOString(),
          reauth_secret_ciphertext: null,
          reauth_secret_iv: null,
          reauth_secret_tag: null,
          // A tombstone keeps no reset history and no session.
          identity_reset_times: [],
          identity_reset_session_ciphertext: null,
          identity_reset_session_iv: null,
          identity_reset_session_tag: null,
          identity_reset_session_close_after: null,
        })
        .eq("id", id)
        .eq("state", "deactivating")
        .select(MATRIX_ACCOUNT_COLUMNS)
        .maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
    },

    async takeResetSlot(id, sealed, limits) {
      const { data, error } = await db.rpc("matrix_take_identity_reset_slot", {
        p_account_id: id,
        p_max: limits.max,
        p_window: `${limits.windowSeconds} seconds`,
        p_close_after: `${limits.closeAfterSeconds} seconds`,
        p_session_ciphertext: sealed.identity_reset_session_ciphertext,
        p_session_iv: sealed.identity_reset_session_iv,
        p_session_tag: sealed.identity_reset_session_tag,
      });
      if (error) return { ok: false, error };
      if (data === "taken" || data === "limited" || data === "pending" || data === "not_active") return { ok: true, data };
      return { ok: false, error: new Error("unexpected answer from matrix_take_identity_reset_slot") };
    },

    async clearResetSession(id, ciphertext) {
      const { data, error } = await table()
        .update({
          identity_reset_session_ciphertext: null,
          identity_reset_session_iv: null,
          identity_reset_session_tag: null,
          identity_reset_session_close_after: null,
        })
        .eq("id", id)
        .eq("identity_reset_session_ciphertext", ciphertext)
        .select("id")
        .maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: data !== null };
    },

    async findById(id) {
      const { data, error } = await table().select(MATRIX_ACCOUNT_COLUMNS).eq("id", id).maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
    },

    async findSink(serverName) {
      const { data, error } = await table()
        .select(MATRIX_ACCOUNT_COLUMNS)
        .eq("server_name", serverName)
        .eq("kind", "reset_sink")
        .neq("state", "deactivated")
        .maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
    },

    async insertSink(sink) {
      const { data, error } = await table()
        .insert({
          id: sink.id,
          kind: "reset_sink",
          owner_user_id: null,
          server_name: sink.serverName,
          localpart: sink.localpart,
          state: "provisioning",
          ...sink.sealed,
        })
        .select(MATRIX_ACCOUNT_COLUMNS)
        .single();
      if (error) {
        if ((error as { code?: unknown }).code === UNIQUE_VIOLATION) return { ok: true, data: "duplicate" };
        return { ok: false, error };
      }
      return { ok: true, data: data as MatrixAccountRow };
    },

    async markSinkActive(id, now) {
      const { data, error } = await table()
        .update({ state: "active", provisioned_at: now.toISOString(), updated_at: now.toISOString() })
        .eq("id", id)
        .eq("kind", "reset_sink")
        .eq("state", "provisioning")
        .select(MATRIX_ACCOUNT_COLUMNS)
        .maybeSingle();
      if (error) return { ok: false, error };
      return { ok: true, data: (data as MatrixAccountRow | null) ?? null };
    },
  };
}
