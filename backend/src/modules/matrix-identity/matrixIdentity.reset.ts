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
// to its route and method only, and records a completed stage before it
// compares the authenticated user with the requester (shown on the harness;
// matrixIdentity.homeserver.ts, uiaPasswordStage). So:
//
// - the password never leaves the backend, and the backend never holds the
//   person's Matrix access token;
// - the backend completes stages only on the signing-key route: a session
//   opened on any other route (deactivation, device deletion) is refused by
//   Synapse before the password is checked, and is read without a password
//   first so it is never even sent;
// - a session completed this way authorises replacing THIS person's keys
//   only (another account presenting it is refused), but Synapse keeps it
//   usable until it expires (48 hours after it was opened): within that time
//   whoever holds both the session id and an access token of the person could
//   replace the keys again. The id travels only between the person's client,
//   the backend and the homeserver, and is never logged.
//
// Each authorisation needs a sign-in in the last five minutes and MFA when
// enrolled (routes), takes one of three resets in a 24-hour window (durable,
// on the row), is written to the audit log (ids and a coarse network only),
// and sends an email notice to the account's address BEFORE the stage is
// completed: no notice, no reset (matrixIdentity.notice.ts).
//
// The password is not rotated afterwards: under `only_for_reauth` no route
// can change it (admin and user password changes are refused; harness proof),
// so the same password authorises the next reset too.
import type { MatrixIdentityResetResponse } from "@mike/contracts";
import type { Db } from "../../lib/db";
import { failure, internalFailure, ok, type ServiceResult } from "../../lib/serviceResult";
import {
  activeAccountOf,
  bridge,
  homeserverFailure,
  UNAVAILABLE,
  type BridgeOverrides,
} from "./matrixIdentity.context";
import { resetNoticeSender, type ResetNoticeSender } from "./matrixIdentity.notice";
import { openReauthSecret } from "./matrixIdentity.secrets";
import { matrixUserId, secretBinding } from "./matrixIdentity.shared";

export const IDENTITY_RESETS_PER_WINDOW = 3;
export const IDENTITY_RESET_WINDOW_MS = 24 * 60 * 60 * 1000;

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

export const RATE_LIMITED_CODE = "identity_reset_rate_limited";

export interface ResetOverrides extends BridgeOverrides {
  notice?: ResetNoticeSender;
}

export async function authorizeIdentityReset(
  db: Db,
  args: { userId: string; session: unknown; network: string | null },
  overrides: ResetOverrides = {},
): Promise<ServiceResult<MatrixIdentityResetResponse>> {
  const b = bridge(db, overrides);
  if (!b) return UNAVAILABLE();
  if (b.config.identityReset !== "allowed" || !b.config.reauthEncryptionSecret) return NOT_FOR_THIS_ACCOUNT();
  if (typeof args.session !== "string" || !SESSION_ID.test(args.session)) return BAD_SESSION();
  const session = args.session;
  const notice = overrides.notice ?? resetNoticeSender();
  if (!notice.configured) return NOT_CONFIGURED();

  const account = await activeAccountOf(b, args.userId);
  if (!account.ok) return account;
  const row = account.data;
  const ids = { account_id: row.id };
  if (!row.reauth_secret_ciphertext) return NOT_FOR_THIS_ACCOUNT();
  // Decrypted only to check it still opens; the value is used further down.
  if (openReauthSecret(b.config.reauthEncryptionSecret, row, secretBinding(row)) === null) {
    b.log("stored re-authentication secret does not decrypt; identity reset refused", ids);
    return NOT_FOR_THIS_ACCOUNT();
  }
  const userId = matrixUserId(row.localpart, row.server_name);

  // The admin service account needs a published master key of its own so
  // that its request reaches Synapse's interactive-auth check at all.
  const admin = await b.homeserver.adminUserId();
  if (!admin.ok) return homeserverFailure("whoami", admin.failure);
  const prepared = await b.homeserver.ensureAdminCrossSigning(admin.data);
  if (!prepared.ok) return homeserverFailure("admin_cross_signing", prepared.failure);

  // Read the session first, with no password: it must be an open session on
  // the signing-key route.
  const before = await b.homeserver.uiaPasswordStage({ adminUserId: admin.data, session });
  if (!before.ok) return homeserverFailure("read_session", before.failure);
  if (before.data === "other_operation" || before.data === "unknown_session") return BAD_SESSION();
  // Already complete (a retry after an answer that was lost): nothing is
  // released again. If it was completed for someone else, the client's own
  // upload is refused by the homeserver.
  if (before.data === "completed") return ok({ status: "authorized" });
  if (before.data !== "open") return internalFailure(new Error(`unexpected session state before reset: ${before.data}`));

  // One of the window's resets, taken durably before anything is released.
  let slot: Awaited<ReturnType<typeof b.store.takeResetSlot>> | null = null;
  for (let tries = 0; tries < 3; tries += 1) {
    const current = tries === 0 ? ok(row) : await activeAccountOf(b, args.userId);
    if (!current.ok) return current;
    slot = await b.store.takeResetSlot(current.data, b.now(), IDENTITY_RESETS_PER_WINDOW, IDENTITY_RESET_WINDOW_MS);
    if (!slot.ok || slot.data !== null) break;
  }
  if (!slot || !slot.ok) return internalFailure(slot && !slot.ok ? slot.error : new Error("reset slot not taken"));
  if (slot.data === "limited") {
    return failure("conflict", "Too many identity resets today. Try again tomorrow.", RATE_LIMITED_CODE);
  }
  if (slot.data === null) return failure("conflict", "Chat is busy. Try again in a moment.", "chat_identity_busy");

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
    return internalFailure(error);
  }
  // The notice before release, too: no notice, no reset.
  if (!(await notice.send({ userId: args.userId, at }))) {
    return internalFailure(new Error("identity reset notice was not accepted"));
  }

  let password = openReauthSecret(b.config.reauthEncryptionSecret, row, secretBinding(row));
  if (password === null) return NOT_FOR_THIS_ACCOUNT();
  const submitted = await b.homeserver.uiaPasswordStage({ adminUserId: admin.data, session, user: { userId, password } });
  password = null;
  const failed = async (detail: Record<string, unknown>) => {
    await b.audit({ userId: args.userId, action: "chat.identity_reset.failed", status: "failed", surface: "chat", detail: { matrix_account_id: row.id, ...detail } });
  };
  if (!submitted.ok) {
    await failed({ step: "submit" });
    return homeserverFailure("submit_password_stage", submitted.failure);
  }
  if (submitted.data === "wrong_password") {
    // The stored password is the account's own unless the row was tampered
    // with or adopted wrongly; either way an operator must look.
    b.log("ALERT stored re-authentication password was refused by the homeserver", ids);
    await failed({ step: "submit", outcome: submitted.data });
    return internalFailure(new Error("re-authentication password refused"));
  }
  // Confirm, again without a password, that the stage is now complete.
  const after = await b.homeserver.uiaPasswordStage({ adminUserId: admin.data, session });
  if (!after.ok) {
    await failed({ step: "confirm" });
    return homeserverFailure("confirm_session", after.failure);
  }
  if (after.data !== "completed") {
    await failed({ step: "confirm", outcome: after.data });
    return internalFailure(new Error(`identity reset stage not completed: ${after.data}`));
  }
  return ok({ status: "authorized" });
}
