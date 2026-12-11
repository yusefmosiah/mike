// Closing a person's chat account: the first step of account deletion, and
// the facade function organisation offboarding (S9) may call later.
//
// For each of the person's rows that is not closed yet:
//   1. compare-and-set the row to `deactivating` (a provisioning row only once
//      its lease is free, so no attempt is still registering);
//   2. delete every device on the homeserver (their access and refresh tokens
//      and device keys go with them);
//   3. deactivate the account with erase (admin API);
//   4. compare-and-set the row to `deactivated`, dropping any stored
//      re-authentication password.
// Every step is idempotent, so a crash or a homeserver failure between steps
// is repaired by running the whole thing again: a `deactivating` row resumes
// at step 2.
//
// A `conflict` row is closed WITHOUT touching the homeserver. The account at
// its localpart is not one the bridge created and no token was ever minted
// for it: it is an operator's incident (docs/matrix-identity.md), and erasing
// it would destroy what the operator needs to look at. The row keeps its
// conflict_detected_at, and an ALERT is logged.
//
// The database enforces the order (20261211_02_matrix_account_lifecycle.sql):
// an auth user whose row is not `deactivated` cannot be deleted. A closed row
// outlives its owner as a tombstone with no owner and no secret, keeping the
// localpart reserved so it is never given to anyone else.
//
// With the bridge switched off and no rows, this does nothing (account
// deletion behaves as before). With rows the bridge can no longer reach
// (switched off, or rows on another server name), it fails, and the deletion
// waits for an operator: it is delayed, never skipped.
import type { Db } from "../../lib/db";
import { failure, internalFailure, ok, type ServiceResult } from "../../lib/serviceResult";
import { bridge, describeFailure, readyMatrixIdentityConfig, type BridgeOverrides } from "./matrixIdentity.context";
import { deleteEveryDevice } from "./matrixIdentity.devices";
import { MATRIX_ACCOUNTS_TABLE, matrixUserId, type MatrixAccountRow } from "./matrixIdentity.shared";
import { dbAccountStore } from "./matrixIdentity.store";

export interface CloseSummary {
  /** Rows closed by this call. */
  closed: number;
  /** Rows that were already closed. */
  alreadyClosed: number;
}

const MAX_ROUNDS = 5;

export async function closeMatrixAccountsForUser(
  db: Db,
  userId: string,
  overrides: BridgeOverrides = {},
): Promise<ServiceResult<CloseSummary>> {
  // Rows are looked up even while the bridge is off: a row left from when it
  // was on must still block deletion until it is closed.
  const store = overrides.store ?? dbAccountStore(db);
  const found = await store.findAllForOwner(userId);
  if (!found.ok) return internalFailure(found.error);
  const open = found.data.filter((row) => row.state !== "deactivated");
  const summary: CloseSummary = { closed: 0, alreadyClosed: found.data.length - open.length };
  if (open.length === 0) return ok(summary);

  const config = overrides.config === undefined ? readyMatrixIdentityConfig() : overrides.config;
  const b = config ? bridge(db, { ...overrides, config, store }) : null;
  if (!b) {
    return failure(
      "unavailable",
      "The chat account cannot be closed while chat is not configured on this server.",
      "chat_identity_unconfigured",
    );
  }

  for (const initial of open) {
    if (initial.server_name !== b.config.serverName) {
      return failure(
        "unavailable",
        "The chat account is on a server this one is no longer configured for.",
        "chat_identity_unconfigured",
      );
    }
    const closed = await closeRow(b, initial);
    if (!closed.ok) return closed;
    summary.closed += 1;
  }
  return ok(summary);
}

async function closeRow(
  b: NonNullable<ReturnType<typeof bridge>>,
  initial: MatrixAccountRow,
): Promise<ServiceResult<MatrixAccountRow>> {
  const ids = { account_id: initial.id };
  let row = initial;
  for (let round = 0; round < MAX_ROUNDS && row.state !== "deactivating"; round += 1) {
    if (row.state === "deactivated") return ok(row);
    const now = b.now();
    if (
      row.state === "provisioning" &&
      row.provisioning_lease_until !== null &&
      Date.parse(row.provisioning_lease_until) >= now.getTime()
    ) {
      // An attempt may be registering right now: try again after its lease.
      return failure("conflict", "Chat is being set up for this account; closing it must wait.", "chat_identity_busy");
    }
    const begun = await b.store.beginDeactivation(row, now);
    if (!begun.ok) return internalFailure(begun.error);
    if (begun.data) {
      row = begun.data;
      break;
    }
    // The row moved meanwhile: read it again.
    const reread = await b.store.findAllForOwner(initial.owner_user_id ?? "");
    if (!reread.ok) return internalFailure(reread.error);
    const again = reread.data.find((r) => r.id === initial.id);
    if (!again) return internalFailure(new Error("matrix account row disappeared while closing it"));
    row = again;
  }
  if (row.state !== "deactivating") {
    return failure("conflict", "Chat is busy for this account; closing it must wait.", "chat_identity_busy");
  }

  if (row.conflict_detected_at !== null) {
    b.log(
      "ALERT closed a conflict row without touching the homeserver account at its localpart; an operator must still resolve it",
      ids,
    );
  } else {
    // A positive signal that this is the configured homeserver before any
    // "gone" is believed: the admin token works and its account is on the
    // configured server name. Anything else fails and is retried.
    const admin = await b.homeserver.adminUserId();
    if (!admin.ok) return closeFailed(b, ids, "whoami", admin.failure);
    if (!admin.data.endsWith(`:${row.server_name}`)) {
      b.log("ALERT the homeserver's admin account is not on the configured server name; chat account not closed", ids);
      return internalFailure(new Error("chat account not closed: step=whoami kind=wrong_homeserver"));
    }
    // "No such account" is acceptable only for a row that never became
    // active: its registration may never have reached the homeserver.
    // Synapse never deletes an account, so for a row that did become active
    // it means something is wrong (a restored homeserver database, a
    // misrouted request), and an operator must look.
    const missingIsFine = row.provisioned_at === null;
    const userId = matrixUserId(row.localpart, row.server_name);
    const devices = await deleteEveryDevice(b.homeserver, userId);
    if (!devices.ok) return closeFailed(b, ids, devices.step, devices.failure);
    if (devices.missing && !missingIsFine) {
      b.log("ALERT a chat account that was active is missing from the homeserver; chat account not closed", ids);
      return closeFailed(b, ids, "list_devices", { kind: "not_found" });
    }
    const deactivated = await b.homeserver.deactivateUser(userId);
    if (!deactivated.ok && !(deactivated.failure.kind === "not_found" && missingIsFine)) {
      return closeFailed(b, ids, "deactivate", deactivated.failure);
    }
  }

  const marked = await b.store.markDeactivated(row.id, b.now());
  if (!marked.ok) return internalFailure(marked.error);
  if (!marked.data) return internalFailure(new Error("matrix account row left deactivating while closing it"));
  return ok(marked.data);
}

function closeFailed(
  b: NonNullable<ReturnType<typeof bridge>>,
  ids: Record<string, unknown>,
  step: string,
  why: Parameters<typeof describeFailure>[0],
): ServiceResult<never> {
  b.log("homeserver call failed while closing a chat account; account deletion will retry", { ...ids, step, ...{ failure: describeFailure(why) } });
  return internalFailure(new Error(`chat account not closed: step=${step} ${describeFailure(why)}`));
}

/** One line for a job error or a log: the failure's code or kind, never homeserver text. */
export function describeCloseFailure(result: Exclude<ServiceResult<unknown>, { ok: true }>): string {
  if (result.kind === "error") {
    return result.error instanceof Error && result.error.message.startsWith("chat account not closed:")
      ? result.error.message
      : "chat account not closed: internal error";
  }
  return `chat account not closed: ${result.code ?? result.kind}`;
}

/** The person's chat accounts not yet closed; null when the table cannot be read. */
export async function countOpenChatAccounts(db: Db, userId: string, overrides: BridgeOverrides = {}): Promise<number | null> {
  const store = overrides.store ?? dbAccountStore(db);
  const found = await store.findAllForOwner(userId);
  if (!found.ok) return null;
  return found.data.filter((row) => row.state !== "deactivated").length;
}

export type ChatAccountsAwaitingBridge =
  | { status: "fine" }
  | { status: "waiting"; open: number }
  | { status: "unreadable" };

/**
 * At startup: person accounts the bridge cannot close as configured now
 * (switched off, or on another server name). Their owners' account
 * deletions wait until it can. "unreadable" when the table cannot be read,
 * for example because its migrations were not applied; account deletion
 * then fails too.
 */
export async function chatAccountsAwaitingBridge(
  db: Db,
  config = readyMatrixIdentityConfig(),
): Promise<ChatAccountsAwaitingBridge> {
  let query = db.from(MATRIX_ACCOUNTS_TABLE).select("id").eq("kind", "person").neq("state", "deactivated");
  if (config) query = query.neq("server_name", config.serverName);
  const { data, error } = await query;
  if (error) return { status: "unreadable" };
  const open = (data ?? []).length;
  return open === 0 ? { status: "fine" } : { status: "waiting", open };
}
