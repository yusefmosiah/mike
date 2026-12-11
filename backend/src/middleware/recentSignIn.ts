// "Sign in again to continue": a step-up for actions that cannot be undone,
// such as removing every chat device or resetting a chat identity. MFA alone
// (requireMfaIfEnrolled) proves the session passed MFA at some point; this
// proves someone authenticated within the last few minutes, so a session
// cookie left in a browser, or copied out of one, is not enough on its own.
//
// It reads the `amr` claim of the GoTrue access token requireAuth already
// verified (res.locals.token; requireAuth must run first). GoTrue records
// there each way the session authenticated and WHEN: a password or one-time
// code sign-in, an OAuth sign-in, an MFA verification. Refreshing the token
// keeps those times; it does not add a new one. The newest entry is when the
// person last proved who they are.
import type { NextFunction, Request, Response } from "express";

/** Five minutes, as the design asks for identity reset. */
export const RECENT_SIGN_IN_SECONDS = 5 * 60;

/** The newest authentication time in the token's `amr` claim, in seconds; null when there is none. */
export function lastAuthenticatedAt(token: string): number | null {
  const [, payload] = token.split(".");
  if (!payload) return null;
  let claims: unknown;
  try {
    claims = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
  } catch {
    return null;
  }
  const amr = (claims as { amr?: unknown } | null)?.amr;
  if (!Array.isArray(amr)) return null;
  let newest: number | null = null;
  for (const entry of amr) {
    const timestamp = (entry as { timestamp?: unknown } | null)?.timestamp;
    if (typeof timestamp === "number" && Number.isFinite(timestamp) && (newest === null || timestamp > newest)) {
      newest = timestamp;
    }
  }
  return newest;
}

export function requireRecentSignIn(maxAgeSeconds: number = RECENT_SIGN_IN_SECONDS, now: () => number = Date.now) {
  return function recentSignIn(_req: Request, res: Response, next: NextFunction): void {
    const token = typeof res.locals.token === "string" ? res.locals.token : "";
    const at = token ? lastAuthenticatedAt(token) : null;
    const age = at === null ? Number.POSITIVE_INFINITY : now() / 1000 - at;
    // A small allowance for a clock ahead of ours; never a time in the future beyond it.
    if (!(age <= maxAgeSeconds && age >= -30)) {
      res.status(403).json({
        code: "recent_sign_in_required",
        detail: "Sign in again to continue.",
      });
      return;
    }
    next();
  };
}
