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
import type { SealedSecret } from "./matrixIdentity.secrets";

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
  };
}
