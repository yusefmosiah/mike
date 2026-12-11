// Row types, the localpart format and the re-authentication password, shared
// by the module's topic files (not exported through the facade).
import crypto from "node:crypto";
import { carriesProductName } from "../../lib/matrixIdentityConfig";

export const MATRIX_ACCOUNTS_TABLE = "matrix_accounts";

export type MatrixAccountState = "provisioning" | "active" | "conflict" | "deactivating" | "deactivated";

/** One row of public.matrix_accounts (backend/migrations/20261211_01_matrix_accounts.sql). */
export interface MatrixAccountRow {
  id: string;
  /** `reset_sink`: the one owner-less account per home that closes reset sessions (matrixIdentity.sink.ts). */
  kind: "person" | "reset_sink";
  /** Null only on a closed row whose owner was deleted (a tombstone). */
  owner_user_id: string | null;
  server_name: string;
  localpart: string;
  state: MatrixAccountState;
  reauth_secret_ciphertext: string | null;
  reauth_secret_iv: string | null;
  reauth_secret_tag: string | null;
  provisioning_attempts: number;
  provisioning_lease_until: string | null;
  created_at: string;
  updated_at: string;
  provisioned_at: string | null;
  conflict_detected_at: string | null;
  deactivation_requested_at: string | null;
  deactivated_at: string | null;
  /** When recent identity resets were authorised (database time); at most three in any 24 hours. */
  identity_reset_times: unknown[];
  /** The interactive-auth session of the reset just authorised, sealed; null once closed. */
  identity_reset_session_ciphertext: string | null;
  identity_reset_session_iv: string | null;
  identity_reset_session_tag: string | null;
  /** When the backend closes that session at the latest. */
  identity_reset_session_close_after: string | null;
}

export const MATRIX_ACCOUNT_COLUMNS = [
  "id",
  "kind",
  "owner_user_id",
  "server_name",
  "localpart",
  "state",
  "reauth_secret_ciphertext",
  "reauth_secret_iv",
  "reauth_secret_tag",
  "provisioning_attempts",
  "provisioning_lease_until",
  "created_at",
  "updated_at",
  "provisioned_at",
  "conflict_detected_at",
  "deactivation_requested_at",
  "deactivated_at",
  "identity_reset_times",
  "identity_reset_session_ciphertext",
  "identity_reset_session_iv",
  "identity_reset_session_tag",
  "identity_reset_session_close_after",
].join(", ");

/** A person's localpart: `p` and 20 characters of lower-case base32 (RFC 4648). */
export const PERSON_LOCALPART = /^p[a-z2-7]{20}$/;
const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";

/**
 * A new random person localpart (100 bits). Never derived from the account
 * id, the email, the display name or the product name: it goes into
 * permanent room state on every home that federates with this one.
 */
export function newPersonLocalpart(
  randomIndex: (size: number) => number = crypto.randomInt,
  productName?: string,
): string {
  for (;;) {
    let out = "p";
    for (let i = 0; i < 20; i += 1) out += BASE32[randomIndex(BASE32.length)];
    // Random letters can spell a short product name (about 1 in 60,000 for a
    // four-letter one); such a draw is thrown away rather than published.
    if (!carriesProductName(out, productName)) return out;
  }
}

export function isPersonLocalpart(value: unknown): value is string {
  return typeof value === "string" && PERSON_LOCALPART.test(value);
}

export function matrixUserId(localpart: string, serverName: string): string {
  return `@${localpart}:${serverName}`;
}

/** The secret's associated-data binding: the row it was sealed for. */
export function secretBinding(row: Pick<MatrixAccountRow, "id" | "owner_user_id" | "server_name" | "localpart">): {
  accountId: string;
  ownerUserId: string;
  serverName: string;
  localpart: string;
} {
  return { accountId: row.id, ownerUserId: row.owner_user_id ?? "", serverName: row.server_name, localpart: row.localpart };
}

/**
 * The account's re-authentication password: 256 bits from the CSPRNG. Under
 * `password_config: only_for_reauth` it cannot sign in; it is the only thing
 * that can authorise replacing the account's cross-signing identity. Never
 * returned by a route and never logged.
 */
export function newReauthPassword(): string {
  return crypto.randomBytes(32).toString("base64url");
}
