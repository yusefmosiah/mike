// "Sign in again to continue": a step-up for actions that cannot be undone,
// such as removing chat devices or resetting a chat identity. MFA alone
// (requireMfaIfEnrolled) proves only that the session passed MFA at some
// point; this asks that the person signed in recently, so a session cookie
// left in a browser, or copied out of one, is not enough on its own.
//
// It reads the `amr` claim of the GoTrue access token requireAuth already
// verified (res.locals.token). GoTrue (v2.189.0, the version
// docker-compose.yml pins) keeps one entry per authentication method per
// session, with the time that method last succeeded in it (internal/models/
// amr.go, an upsert). A refresh keeps those times.
//
// Not every method is a sign-in. Some are things a session can do to itself
// with nothing but the session: enrol and verify a new TOTP factor (no
// password asked), register a passkey. Counting those would let a stolen
// session refresh its own "last sign-in". So each method GoTrue v2.189.0 can
// write (internal/models/factor.go) is decided here, and anything else counts
// for nothing:
//
//   first factor, counts as a sign-in:
//     password       email and password (POST /token?grant_type=password)
//     oauth          a social provider (Google here)
//     sso/saml       an enterprise identity provider
//     magiclink      an emailed sign-in link through the PKCE flow
//   second factor, never a sign-in, needed on top when MFA is enrolled:
//     totp, mfa/phone, mfa/webauthn
//   never:
//     otp            on this GoTrue the implicit-flow and code verification
//                    of EVERY emailed link (sign-up, invite, password
//                    recovery, magic link) records `otp`, so it cannot be told
//                    apart from a recovery; this app offers no one-time-code
//                    sign-in
//     recovery       a password-reset link; must not unlock a destructive
//                    chat action
//     invite, email/signup, email_change
//                    proof of a mailbox at one moment, not a sign-in
//     passkey, web3  can be registered or linked from an existing session
//     anonymous, token_refresh, oauth_provider/authorization_code
//                    not a sign-in by the person
//
// The rule: the newest first-factor entry is at most `maxAgeSeconds` old.
// When the person has MFA enrolled (requireMfaIfEnrolled records GoTrue's
// next level in res.locals.mfaNextLevel; it must run first), the session must
// also be aal2 and hold a second-factor entry no older than that first-factor
// entry: both factors, in this session, recently. A session that enrols a new
// factor therefore gains nothing, because its first-factor time stays old.
//
// What this cannot stop on its own: whoever can sign in afresh. A stolen
// session can change the password (GoTrue asks for no current password by
// default) and then sign in with the new one. The chat bridge's routes add a
// cooling-off period after any credential change for that
// (matrixIdentity.context.ts, credentialCooldown); see "Fresh sign-in" in
// docs/matrix-identity.md for it and for the GoTrue settings that bear on it.
import type { NextFunction, Request, Response } from "express";

/** Five minutes, as the design asks for identity reset. */
export const RECENT_SIGN_IN_SECONDS = 5 * 60;

/** Clock skew allowed for a timestamp slightly ahead of ours. */
const FUTURE_SKEW_SECONDS = 30;

export const FIRST_FACTOR_METHODS: ReadonlySet<string> = new Set(["password", "oauth", "sso/saml", "magiclink"]);
export const SECOND_FACTOR_METHODS: ReadonlySet<string> = new Set(["totp", "mfa/phone", "mfa/webauthn"]);

export interface AuthenticationClaims {
  aal: string | null;
  amr: Array<{ method: string; timestamp: number }>;
}

/** The token's `aal` and well-formed `amr` entries; null when the token cannot be read. */
export function authenticationClaims(token: string): AuthenticationClaims | null {
  const [, payload] = token.split(".");
  if (!payload) return null;
  let claims: unknown;
  try {
    claims = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
  } catch {
    return null;
  }
  if (!claims || typeof claims !== "object") return null;
  const raw = (claims as { amr?: unknown }).amr;
  const aal = (claims as { aal?: unknown }).aal;
  const amr: AuthenticationClaims["amr"] = [];
  if (Array.isArray(raw)) {
    for (const entry of raw) {
      const method = (entry as { method?: unknown } | null)?.method;
      const timestamp = (entry as { timestamp?: unknown } | null)?.timestamp;
      if (typeof method === "string" && typeof timestamp === "number" && Number.isFinite(timestamp)) {
        amr.push({ method, timestamp });
      }
    }
  }
  return { aal: typeof aal === "string" ? aal : null, amr };
}

export type SignInVerdict =
  | { ok: true }
  | { ok: false; reason: "no_sign_in" | "stale" | "future" | "second_factor_missing" };

const newest = (claims: AuthenticationClaims, methods: ReadonlySet<string>): number | null =>
  claims.amr.reduce<number | null>(
    (best, entry) => (methods.has(entry.method) && (best === null || entry.timestamp > best) ? entry.timestamp : best),
    null,
  );

export function judgeSignIn(
  claims: AuthenticationClaims | null,
  { mfaEnrolled, nowSeconds, maxAgeSeconds = RECENT_SIGN_IN_SECONDS }: { mfaEnrolled: boolean; nowSeconds: number; maxAgeSeconds?: number },
): SignInVerdict {
  if (!claims) return { ok: false, reason: "no_sign_in" };
  const first = newest(claims, FIRST_FACTOR_METHODS);
  if (first === null) return { ok: false, reason: "no_sign_in" };
  const age = nowSeconds - first;
  if (age < -FUTURE_SKEW_SECONDS) return { ok: false, reason: "future" };
  if (age > maxAgeSeconds) return { ok: false, reason: "stale" };
  // A session holding a second factor is held to the MFA rule even if the
  // enrolment lookup said otherwise: it can only make the check stricter.
  const second = newest(claims, SECOND_FACTOR_METHODS);
  if (mfaEnrolled || claims.aal === "aal2" || second !== null) {
    if (claims.aal !== "aal2" || second === null || second < first) {
      return { ok: false, reason: "second_factor_missing" };
    }
    if (nowSeconds - second < -FUTURE_SKEW_SECONDS) return { ok: false, reason: "future" };
  }
  return { ok: true };
}

export function requireRecentSignIn(maxAgeSeconds: number = RECENT_SIGN_IN_SECONDS, now: () => number = Date.now) {
  return function recentSignIn(_req: Request, res: Response, next: NextFunction): void {
    const nextLevel = res.locals.mfaNextLevel;
    if (typeof nextLevel !== "string") {
      // Wiring error: requireMfaIfEnrolled did not run first. Fail closed.
      next(new Error("requireRecentSignIn needs requireMfaIfEnrolled before it"));
      return;
    }
    const token = typeof res.locals.token === "string" ? res.locals.token : "";
    const verdict = judgeSignIn(token ? authenticationClaims(token) : null, {
      mfaEnrolled: nextLevel === "aal2",
      nowSeconds: now() / 1000,
      maxAgeSeconds,
    });
    if (!verdict.ok) {
      res.status(403).json({
        code: "recent_sign_in_required",
        detail: "Sign in again to continue.",
      });
      return;
    }
    next();
  };
}
