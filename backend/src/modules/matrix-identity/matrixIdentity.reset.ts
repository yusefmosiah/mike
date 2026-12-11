// Identity reset (decision D-IDENTITY-RESET, default "allowed"; design §3.4):
// when a person has lost every device, their new device replaces their
// cross-signing identity. The keys are generated on that device and the
// backend never sees them. Synapse asks for one thing before it accepts a
// replacement: the account's re-authentication password, in the
// `m.login.password` stage of user-interactive auth. Only the backend holds
// that password (encrypted, matrixIdentity.secrets.ts).
//
// The backend does NOT hand the password to the browser. The client uploads
// its new keys, gets the homeserver's 401 challenge with a session id, and
// sends the backend only that session id. The backend then completes the
// password stage of THAT session itself, server-to-server, with the admin
// service account's own token, and the client repeats its upload with the
// session. This works because Synapse 1.167 binds an interactive-auth session
// to its route and method (it records which user created a session but does
// not check it on this path), and records a completed stage before it
// compares the authenticated user with the requester. That comparison is the
// real binding: the person's own retry is accepted because the stage was
// completed for the person; anyone else's request with the session is
// refused (shown on the harness; matrixIdentity.homeserver.ts,
// uiaPasswordStage). So:
//
// - the password never leaves the backend, and the backend never holds the
//   person's Matrix access token;
// - the backend completes stages only on the signing-key route: a session
//   opened on any other route (deactivation, device deletion) is refused by
//   Synapse before the password is checked, and is read without a password
//   first so it is never even sent.
//
// A completed session stays usable on Synapse for 48 hours, with any keys,
// any number of times, from any of the person's devices. So the backend
// CLOSES it (matrixIdentity.sink.ts): when the client reports the reset
// finished (finishIdentityReset), or IDENTITY_RESET_CLOSE_AFTER_SECONDS after
// authorisation at the latest (a durable job, closeDueIdentityReset). Until
// then the session id is kept on the row, sealed like the password, so the
// deadline survives a restart. Within that window whoever holds both the
// session id and an access token of the person can still replace the keys.
//
// Each authorisation needs a sign-in in the last five minutes and MFA when
// enrolled (routes), takes one of three resets in any rolling 24 hours
// (database time, on the row), is written to the audit log (ids and a coarse
// network only), and sends an email notice to the account's address BEFORE
// the stage is completed: no notice, no reset (matrixIdentity.notice.ts).
//
// The password is not rotated afterwards: under `only_for_reauth` no route
// can change it (admin and user password changes are refused; harness proof),
// so the same password authorises the next reset too.
import type { MatrixIdentityResetFinishResponse, MatrixIdentityResetResponse } from "@mike/contracts";
import type { Db } from "../../lib/db";
import { enqueueDbJob } from "../../lib/dbq/enqueue";
import { DbJobDeferredError, type DbJob } from "../../lib/dbq/types";
import { failure, internalFailure, ok, type ServiceResult } from "../../lib/serviceResult";
import {
  activeAccountOf,
  bridge,
  credentialCooldown,
  homeserverFailure,
  UNAVAILABLE,
  type Bridge,
  type BridgeOverrides,
} from "./matrixIdentity.context";
import { resetNoticeSender, type ResetNoticeSender } from "./matrixIdentity.notice";
import { openReauthSecret, openResetSession, sealResetSession } from "./matrixIdentity.secrets";
import { matrixUserId, secretBinding, type MatrixAccountRow } from "./matrixIdentity.shared";
import { resetSink } from "./matrixIdentity.sink";
import { dbAccountStore } from "./matrixIdentity.store";

export const IDENTITY_RESETS_PER_WINDOW = 3;
export const IDENTITY_RESET_WINDOW_SECONDS = 24 * 60 * 60;
/** How long a completed reset session may stay usable before the backend closes it. */
export const IDENTITY_RESET_CLOSE_AFTER_SECONDS = 2 * 60;
/**
 * Synapse forgets a session 48 hours after it was opened, which was before
 * the backend authorised it; 48 hours after authorisation, closing it is moot.
 */
const SESSION_LIFETIME_MS = 48 * 60 * 60 * 1000;
/** A session the deadline job has failed to close for this long raises an alert. */
export const IDENTITY_RESET_CLOSE_ALERT_AFTER_MS = 10 * 60 * 1000;
/** The deadline job's retry interval: the time it has been failing, from 30 seconds up to 5 minutes. */
const CLOSE_RETRY_MIN_MS = 30 * 1000;
const CLOSE_RETRY_MAX_MS = 5 * 60 * 1000;

export const IDENTITY_RESET_CLOSE_JOB = "matrix.identity_reset.close";

/** Synapse session ids are random letters; anything else is refused before any call. */
const SESSION_ID = /^[A-Za-z0-9._~-]{1,128}$/;

const NOT_FOR_THIS_ACCOUNT = () =>
  failure(
    "conflict",
    "Resetting your chat identity is not available for this account. A new chat account is the only way to continue.",
    "identity_reset_unavailable",
  );

const NOT_CONFIGURED = () =>
  failure("conflict", "Resetting a chat identity is not available on this server right now.", "identity_reset_not_configured");

const BAD_SESSION = () =>
  failure("validation", "That reset request cannot be authorised. Start the reset again.", "identity_reset_session_invalid");

const SESSION_USED = () =>
  failure("conflict", "That reset request was already used. Start the reset again.", "identity_reset_session_used");

export const RATE_LIMITED_CODE = "identity_reset_rate_limited";

export interface ResetOverrides extends BridgeOverrides {
  notice?: ResetNoticeSender;
  /** Make sure the session is closed at `runAt` even if the client never reports back (default: a db_jobs row). */
  scheduleClose?: (accountId: string, runAt: Date) => Promise<void>;
}

function defaultScheduleClose(db: Db) {
  return async (accountId: string, runAt: Date) => {
    await enqueueDbJob(db, {
      kind: IDENTITY_RESET_CLOSE_JOB,
      payload: { matrix_account_id: accountId },
      // One live job per account: a later reset's deadline is read from the
      // row when the job runs, and the job defers itself until then.
      dedupeKey: `${IDENTITY_RESET_CLOSE_JOB}:${accountId}`,
      runAt: runAt.toISOString(),
      // The job paces its own retries (closeDueIdentityReset) and ends by
      // itself 48 hours after authorisation; it must never reach `failed`
      // while the session could still be used.
      maxAttempts: 2_147_483_647,
    });
  };
}

type Admin = { adminUserId: string };

/** The admin account's id, with the published master key its signing-key requests need. */
async function prepareAdmin(b: Bridge): Promise<ServiceResult<Admin>> {
  const admin = await b.homeserver.adminUserId();
  if (!admin.ok) return homeserverFailure("whoami", admin.failure);
  const prepared = await b.homeserver.ensureAdminCrossSigning(admin.data);
  if (!prepared.ok) return homeserverFailure("admin_cross_signing", prepared.failure);
  return ok({ adminUserId: admin.data });
}

/**
 * Close the row's recorded reset session, if any: complete its password
 * stage once more, for the reset sink, so the person's completion is
 * replaced and the session no longer authorises anything; then forget it.
 */
async function closeRecordedSession(b: Bridge, row: MatrixAccountRow, admin: Admin, reason: string): Promise<ServiceResult<null>> {
  const sealed = row.identity_reset_session_ciphertext;
  if (!sealed) return ok(null);
  const ids = { account_id: row.id };
  const secret = b.config.reauthEncryptionSecret;
  const session = secret ? openResetSession(secret, row, secretBinding(row)) : null;
  const expired = sessionExpired(b, row);
  if (session !== null && !expired) {
    const sink = await resetSink(b);
    if (!sink.ok) return sink;
    const closed = await b.homeserver.uiaPasswordStage({ adminUserId: admin.adminUserId, session, user: sink.data });
    if (!closed.ok) return homeserverFailure("close_session", closed.failure);
    if (closed.data === "wrong_password") {
      b.log("ALERT the reset sink's password was refused; an identity-reset session could not be closed", ids);
      return internalFailure(new Error("reset sink password refused"));
    }
    // completed: the stage now belongs to the sink. unknown_session: Synapse
    // has already forgotten it. Anything else cannot happen on a session
    // this backend authorised on the signing-key route.
    if (closed.data !== "completed" && closed.data !== "unknown_session") {
      return internalFailure(new Error(`identity-reset session not closed: ${closed.data}`));
    }
  }
  const cleared = await b.store.clearResetSession(row.id, sealed);
  if (!cleared.ok) return internalFailure(cleared.error);
  if (session === null && !expired) {
    // The session id cannot be read back (the encryption secret was rotated
    // or removed while the reset was open, or the row was altered), so it
    // cannot be closed. Keeping the record would block every later reset
    // and close nothing; it is forgotten, loudly.
    b.log(
      "ALERT a recorded identity-reset session does not decrypt and could not be closed; it may stay usable on the homeserver for up to 48 hours from its authorisation",
      ids,
    );
    await b.audit({
      userId: row.owner_user_id ?? "",
      action: "chat.identity_reset.close_failed",
      surface: "chat",
      detail: {
        matrix_account_id: row.id,
        reason,
        cause: "session_unreadable",
        usable_until: authorisedAt(row) === null ? null : new Date(authorisedAt(row)! + SESSION_LIFETIME_MS).toISOString(),
      },
    });
    return ok(null);
  }
  await b.audit({
    userId: row.owner_user_id ?? "",
    action: "chat.identity_reset.closed",
    surface: "chat",
    detail: { matrix_account_id: row.id, reason: expired ? "expired" : reason },
  });
  return ok(null);
}

/** When the recorded reset was authorised: its close deadline less the grace period. */
function authorisedAt(row: MatrixAccountRow): number | null {
  if (!row.identity_reset_session_close_after) return null;
  return Date.parse(row.identity_reset_session_close_after) - IDENTITY_RESET_CLOSE_AFTER_SECONDS * 1000;
}

/** 48 hours after authorisation: Synapse has forgotten the session, so there is nothing left to close. */
function sessionExpired(b: Bridge, row: MatrixAccountRow): boolean {
  const at = authorisedAt(row);
  return at !== null && b.now().getTime() >= at + SESSION_LIFETIME_MS;
}

export async function authorizeIdentityReset(
  db: Db,
  args: { userId: string; session: unknown; network: string | null },
  overrides: ResetOverrides = {},
): Promise<ServiceResult<MatrixIdentityResetResponse>> {
  const b = bridge(db, overrides);
  if (!b) return UNAVAILABLE();
  if (b.config.identityReset !== "allowed" || !b.config.reauthEncryptionSecret) return NOT_FOR_THIS_ACCOUNT();
  const encryption = b.config.reauthEncryptionSecret;
  if (typeof args.session !== "string" || !SESSION_ID.test(args.session)) return BAD_SESSION();
  const session = args.session;
  const notice = overrides.notice ?? resetNoticeSender();
  if (!notice.configured) return NOT_CONFIGURED();
  const scheduleClose = overrides.scheduleClose ?? defaultScheduleClose(db);
  const cooled = await credentialCooldown(b, args.userId);
  if (!cooled.ok) return cooled;

  const account = await activeAccountOf(b, args.userId);
  if (!account.ok) return account;
  let row = account.data;
  const ids = { account_id: row.id };
  if (!row.reauth_secret_ciphertext) return NOT_FOR_THIS_ACCOUNT();
  // Decrypted only to check it still opens; the value is used further down.
  if (openReauthSecret(encryption, row, secretBinding(row)) === null) {
    b.log("stored re-authentication secret does not decrypt; identity reset refused", ids);
    return NOT_FOR_THIS_ACCOUNT();
  }
  const userId = matrixUserId(row.localpart, row.server_name);

  const admin = await prepareAdmin(b);
  if (!admin.ok) return admin;
  // Nothing is authorised that could not be closed again afterwards.
  const sink = await resetSink(b);
  if (!sink.ok) return sink;

  // A reset already recorded on the row.
  if (row.identity_reset_session_ciphertext) {
    const pending = openResetSession(encryption, row, secretBinding(row));
    if (pending === session) {
      // The same request again (an answer that was lost). If its stage is
      // complete, it is this account's: nothing is released again.
      const state = await b.homeserver.uiaPasswordStage({ adminUserId: admin.data.adminUserId, session });
      if (!state.ok) return homeserverFailure("read_session", state.failure);
      if (state.data === "completed") return ok({ status: "authorized" });
      // Recorded but never completed (a failure or crash part-way): close it.
      const closed = await closeRecordedSession(b, row, admin.data, "abandoned");
      if (!closed.ok) return closed;
      return BAD_SESSION();
    }
    // An earlier reset's session that was never reported finished: close it now.
    const closed = await closeRecordedSession(b, row, admin.data, "superseded");
    if (!closed.ok) return closed;
    const reread = await activeAccountOf(b, args.userId);
    if (!reread.ok) return reread;
    row = reread.data;
  }

  // Read the session first, with no password: it must be an open session on
  // the signing-key route.
  const before = await b.homeserver.uiaPasswordStage({ adminUserId: admin.data.adminUserId, session });
  if (!before.ok) return homeserverFailure("read_session", before.failure);
  if (before.data === "other_operation" || before.data === "unknown_session") return BAD_SESSION();
  if (before.data === "completed") {
    // Completed, but not by a reset recorded for this account: for another
    // account, already closed, or by an earlier reset. Which one cannot be
    // read from the homeserver, so it is refused and recorded either way.
    await b.audit({
      userId: args.userId,
      action: "chat.identity_reset.refused",
      status: "failed",
      surface: "chat",
      detail: { matrix_account_id: row.id, reason: "session_already_completed", network: args.network },
    });
    return SESSION_USED();
  }
  if (before.data !== "open") return internalFailure(new Error(`unexpected session state before reset: ${before.data}`));

  // One of the resets allowed in the last 24 hours, taken durably together
  // with the session to close, before anything is released.
  const slot = await b.store.takeResetSlot(row.id, sealResetSession(encryption, session, secretBinding(row)), {
    max: IDENTITY_RESETS_PER_WINDOW,
    windowSeconds: IDENTITY_RESET_WINDOW_SECONDS,
    closeAfterSeconds: IDENTITY_RESET_CLOSE_AFTER_SECONDS,
  });
  if (!slot.ok) return internalFailure(slot.error);
  if (slot.data === "limited") {
    return failure("conflict", "Too many identity resets today. Try again tomorrow.", RATE_LIMITED_CODE);
  }
  if (slot.data === "pending") return failure("conflict", "Chat is busy. Try again in a moment.", "chat_identity_busy");
  if (slot.data === "not_active") return failure("forbidden", "This chat account is closed.", "chat_account_closed");
  const recorded = await b.store.findById(row.id);
  if (!recorded.ok || !recorded.data) return internalFailure(recorded.ok ? new Error("matrix account row disappeared") : recorded.error);
  row = recorded.data;

  // From here, every failure closes the recorded session before answering.
  const abandon = async (result: ServiceResult<never>, reason: string): Promise<ServiceResult<never>> => {
    const closed = await closeRecordedSession(b, row, admin.data, reason);
    if (!closed.ok) b.log("an abandoned identity-reset session was not closed now; its deadline job will close it", ids);
    return result;
  };

  try {
    const closeAfter = row.identity_reset_session_close_after ? new Date(row.identity_reset_session_close_after) : b.now();
    await scheduleClose(row.id, closeAfter);
  } catch (error) {
    return abandon(internalFailure(error), "not_scheduled");
  }

  // Audit before release: a reset the audit log cannot record does not happen.
  const at = b.now();
  try {
    await b.auditRequired({
      userId: args.userId,
      action: "chat.identity_reset.authorized",
      surface: "chat",
      detail: { matrix_account_id: row.id, network: args.network },
    });
  } catch (error) {
    return abandon(internalFailure(error), "not_audited");
  }
  // The notice before release, too: no notice, no reset.
  if (!(await notice.send({ userId: args.userId, at }))) {
    return abandon(internalFailure(new Error("identity reset notice was not accepted")), "notice_refused");
  }

  let password = openReauthSecret(encryption, row, secretBinding(row));
  if (password === null) return abandon(NOT_FOR_THIS_ACCOUNT(), "secret_unreadable");
  const submitted = await b.homeserver.uiaPasswordStage({ adminUserId: admin.data.adminUserId, session, user: { userId, password } });
  password = null;
  const failed = async (detail: Record<string, unknown>) => {
    await b.audit({ userId: args.userId, action: "chat.identity_reset.failed", status: "failed", surface: "chat", detail: { matrix_account_id: row.id, ...detail } });
  };
  if (!submitted.ok) {
    await failed({ step: "submit" });
    return abandon(homeserverFailure("submit_password_stage", submitted.failure), "submit_failed");
  }
  if (submitted.data === "wrong_password") {
    // The stored password is the account's own unless the row was tampered
    // with or adopted wrongly; either way an operator must look.
    b.log("ALERT stored re-authentication password was refused by the homeserver", ids);
    await failed({ step: "submit", outcome: submitted.data });
    return abandon(internalFailure(new Error("re-authentication password refused")), "submit_failed");
  }
  // Confirm, again without a password, that the stage is now complete.
  const after = await b.homeserver.uiaPasswordStage({ adminUserId: admin.data.adminUserId, session });
  if (!after.ok) {
    await failed({ step: "confirm" });
    return abandon(homeserverFailure("confirm_session", after.failure), "confirm_failed");
  }
  if (after.data !== "completed") {
    await failed({ step: "confirm", outcome: after.data });
    return abandon(internalFailure(new Error(`identity reset stage not completed: ${after.data}`)), "confirm_failed");
  }
  return ok({ status: "authorized" });
}

/**
 * The client's replacement went through (or was given up): close the
 * session now instead of at the deadline. Only the caller's own recorded
 * session, named by the caller; idempotent.
 */
export async function finishIdentityReset(
  db: Db,
  args: { userId: string; session: unknown },
  overrides: BridgeOverrides = {},
): Promise<ServiceResult<MatrixIdentityResetFinishResponse>> {
  const b = bridge(db, overrides);
  if (!b) return UNAVAILABLE();
  if (typeof args.session !== "string" || !SESSION_ID.test(args.session)) return BAD_SESSION();
  const account = await activeAccountOf(b, args.userId);
  if (!account.ok) return account;
  const row = account.data;
  if (!row.identity_reset_session_ciphertext) return ok({ status: "closed" });
  const secret = b.config.reauthEncryptionSecret;
  const recorded = secret ? openResetSession(secret, row, secretBinding(row)) : null;
  if (recorded !== null && recorded !== args.session) return BAD_SESSION();
  const admin = await prepareAdmin(b);
  if (!admin.ok) return admin;
  const closed = await closeRecordedSession(b, row, admin.data, "finished");
  if (!closed.ok) return closed;
  return ok({ status: "closed" });
}

/**
 * The deadline job: close the account's recorded session once its time has
 * come, whether or not the client reported back. Throws to be retried;
 * defers itself while the deadline is still ahead.
 */
export async function closeDueIdentityReset(
  db: Db,
  job: Pick<DbJob, "id" | "payload">,
  overrides: BridgeOverrides = {},
): Promise<void> {
  const accountId = job.payload.matrix_account_id;
  if (typeof accountId !== "string") return;
  const ids = { job_id: job.id, account_id: accountId };
  const found = await (overrides.store ?? dbAccountStore(db)).findById(accountId);
  if (!found.ok) throw found.error instanceof Error ? found.error : new Error("matrix account lookup failed");
  const row = found.data;
  if (!row || !row.identity_reset_session_ciphertext || !row.identity_reset_session_close_after) return;
  const b = bridge(db, overrides);
  if (!b) {
    // Switched off: nothing can reach the homeserver. Try again later; the
    // session itself expires on Synapse 48 hours after it was opened, and the
    // first run after the bridge is back forgets the record if it has.
    console.error(
      "[matrix-identity] ALERT the chat bridge is switched off while an identity-reset session is open; it cannot be closed until the bridge is back",
      ids,
    );
    throw new DbJobDeferredError(new Date(Date.now() + 60 * 60 * 1000).toISOString(), "chat_identity_unconfigured");
  }
  const due = Date.parse(row.identity_reset_session_close_after);
  const now = b.now().getTime();
  if (due > now) throw new DbJobDeferredError(new Date(due).toISOString(), "identity_reset_not_due");

  // Past 48 hours from authorisation the record is only forgotten, which
  // needs no homeserver.
  let admin: Admin = { adminUserId: "" };
  let closed: ServiceResult<null>;
  if (sessionExpired(b, row)) {
    closed = await closeRecordedSession(b, row, admin, "deadline");
  } else {
    const prepared = await prepareAdmin(b);
    closed = prepared.ok ? await closeRecordedSession(b, row, (admin = prepared.data), "deadline") : prepared;
  }
  if (closed.ok) return;

  // Not closed. Retry, on this job's own schedule, until it is closed or
  // 48 hours have passed since authorisation (the next run then forgets
  // it): a deferral spends no attempts, so the job cannot reach `failed`
  // while the session could still be used.
  const failingFor = now - due;
  if (failingFor >= IDENTITY_RESET_CLOSE_ALERT_AFTER_MS) {
    b.log("ALERT an identity-reset session has not been closed for over 10 minutes; it stays usable on the homeserver until it is", ids);
  } else {
    b.log("an identity-reset session could not be closed yet; retrying", ids);
  }
  const retryIn = Math.min(Math.max(failingFor, CLOSE_RETRY_MIN_MS), CLOSE_RETRY_MAX_MS);
  throw new DbJobDeferredError(new Date(now + retryIn).toISOString(), "identity_reset_close_retry");
}
