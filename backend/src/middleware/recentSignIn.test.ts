import { describe, expect, it, vi } from "vitest";
import {
  authenticationClaims,
  FIRST_FACTOR_METHODS,
  judgeSignIn,
  requireRecentSignIn,
  RECENT_SIGN_IN_SECONDS,
  SECOND_FACTOR_METHODS,
} from "./recentSignIn";

const NOW = Date.parse("2026-12-11T10:00:00.000Z");
const S = Math.floor(NOW / 1000);

function token(claims: Record<string, unknown>): string {
  const part = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
  return `${part({ alg: "HS256" })}.${part(claims)}.signature`;
}

function run(tokenValue: unknown, mfaNextLevel: unknown = "aal1") {
  const res = { locals: { token: tokenValue, mfaNextLevel }, status: vi.fn(), json: vi.fn() };
  res.status.mockReturnValue(res);
  const next = vi.fn();
  requireRecentSignIn(RECENT_SIGN_IN_SECONDS, () => NOW)({} as never, res as never, next);
  return { res, next };
}

const judge = (claims: Record<string, unknown>, mfaEnrolled = false) =>
  judgeSignIn(authenticationClaims(token(claims)), { mfaEnrolled, nowSeconds: S });

// Every method GoTrue v2.189.0 can write into `amr` (internal/models/factor.go).
const GOTRUE_METHODS = [
  "oauth", "password", "otp", "totp", "mfa/phone", "mfa/webauthn", "sso/saml", "recovery", "invite",
  "magiclink", "email/signup", "email_change", "token_refresh", "anonymous", "web3",
  "oauth_provider/authorization_code", "passkey",
];

describe("which amr methods count", () => {
  it("decides every method GoTrue v2.189.0 writes, explicitly", () => {
    expect([...FIRST_FACTOR_METHODS].sort()).toEqual(["magiclink", "oauth", "password", "sso/saml"]);
    expect([...SECOND_FACTOR_METHODS].sort()).toEqual(["mfa/phone", "mfa/webauthn", "totp"]);
    for (const method of GOTRUE_METHODS) {
      const verdict = judge({ aal: "aal1", amr: [{ method, timestamp: S - 10 }] });
      expect({ method, ok: verdict.ok }).toEqual({ method, ok: FIRST_FACTOR_METHODS.has(method) });
    }
  });

  it("never counts a recovery link, a one-time code, an invite or a sign-up link as a sign-in", () => {
    for (const method of ["recovery", "otp", "invite", "email/signup", "email_change", "passkey", "web3", "anonymous", "token_refresh", "something/new"]) {
      expect(judge({ aal: "aal1", amr: [{ method, timestamp: S }] })).toEqual({ ok: false, reason: "no_sign_in" });
    }
  });

  it("never counts a second factor as a sign-in: a session that enrols a new TOTP factor gains nothing", () => {
    // The stolen-session path: signed in an hour ago, enrolled and verified a new factor just now.
    expect(judge({ aal: "aal2", amr: [{ method: "totp", timestamp: S - 5 }, { method: "password", timestamp: S - 3_600 }] }))
      .toEqual({ ok: false, reason: "stale" });
    expect(judge({ aal: "aal2", amr: [{ method: "totp", timestamp: S - 5 }] })).toEqual({ ok: false, reason: "no_sign_in" });
  });
});

describe("judgeSignIn", () => {
  it("allows a first-factor sign-in within five minutes, without MFA", () => {
    expect(judge({ aal: "aal1", amr: [{ method: "password", timestamp: S - 299 }] })).toEqual({ ok: true });
    expect(judge({ aal: "aal1", amr: [{ method: "oauth", timestamp: S - 1 }] })).toEqual({ ok: true });
    expect(judge({ aal: "aal1", amr: [{ method: "sso/saml", timestamp: S }] })).toEqual({ ok: true });
  });

  it("refuses one older than five minutes, and a time far in the future", () => {
    expect(judge({ aal: "aal1", amr: [{ method: "password", timestamp: S - 301 }] })).toEqual({ ok: false, reason: "stale" });
    expect(judge({ aal: "aal1", amr: [{ method: "password", timestamp: S + 3_600 }] })).toEqual({ ok: false, reason: "future" });
    expect(judge({ aal: "aal1", amr: [{ method: "password", timestamp: S + 20 }] })).toEqual({ ok: true });
  });

  it("takes the newest first-factor entry", () => {
    expect(judge({ aal: "aal1", amr: [{ method: "password", timestamp: S - 9_000 }, { method: "oauth", timestamp: S - 60 }] })).toEqual({ ok: true });
  });

  it("with MFA enrolled, needs an aal2 session whose second factor is no older than its first", () => {
    const both = { aal: "aal2", amr: [{ method: "totp", timestamp: S - 30 }, { method: "password", timestamp: S - 60 }] };
    expect(judge(both, true)).toEqual({ ok: true });
    // Signed in, but has not passed MFA in this session.
    expect(judge({ aal: "aal1", amr: [{ method: "password", timestamp: S - 60 }] }, true)).toEqual({ ok: false, reason: "second_factor_missing" });
    // aal2 from an earlier sign-in's MFA: the second factor predates the fresh first factor.
    expect(judge({ aal: "aal2", amr: [{ method: "password", timestamp: S - 60 }, { method: "totp", timestamp: S - 120 }] }, true))
      .toEqual({ ok: false, reason: "second_factor_missing" });
    // aal2 claimed with no second-factor entry.
    expect(judge({ aal: "aal2", amr: [{ method: "password", timestamp: S - 60 }] }, true)).toEqual({ ok: false, reason: "second_factor_missing" });
    // Equal seconds are the same moment.
    expect(judge({ aal: "aal2", amr: [{ method: "password", timestamp: S - 60 }, { method: "mfa/webauthn", timestamp: S - 60 }] }, true)).toEqual({ ok: true });
  });

  it("holds a session carrying a second factor to the MFA rule even when enrolment was not reported", () => {
    expect(judge({ aal: "aal1", amr: [{ method: "password", timestamp: S - 60 }, { method: "totp", timestamp: S - 30 }] }))
      .toEqual({ ok: false, reason: "second_factor_missing" });
  });

  it("reads nothing from a missing or malformed claim", () => {
    expect(judgeSignIn(null, { mfaEnrolled: false, nowSeconds: S })).toEqual({ ok: false, reason: "no_sign_in" });
    for (const value of ["", "garbage", "a.!!!.b", token({}), token({ amr: "password" }), token({ amr: [null, 7, "password"] }),
      token({ amr: [{ method: "password" }] }), token({ amr: [{ method: "password", timestamp: "1765447200" }] }),
      token({ amr: [{ method: 1, timestamp: S }] }), token({ amr: [{ method: "password", timestamp: Number.NaN }] }), token({ iat: S })]) {
      expect(judgeSignIn(authenticationClaims(value), { mfaEnrolled: false, nowSeconds: S }).ok).toBe(false);
    }
  });
});

describe("requireRecentSignIn", () => {
  it("lets through a recent sign-in", () => {
    const { next, res } = run(token({ aal: "aal1", amr: [{ method: "password", timestamp: S - 299 }] }));
    expect(next).toHaveBeenCalledWith();
    expect(res.status).not.toHaveBeenCalled();
  });

  it("applies the MFA rule when requireMfaIfEnrolled reported an enrolled factor", () => {
    const fresh = token({ aal: "aal1", amr: [{ method: "password", timestamp: S - 10 }] });
    expect(run(fresh, "aal1").next).toHaveBeenCalledWith();
    const { next, res } = run(fresh, "aal2");
    expect(next).not.toHaveBeenCalled();
    expect(res.status).toHaveBeenCalledWith(403);
  });

  it("answers 403 recent_sign_in_required otherwise", () => {
    for (const value of [token({ amr: [{ method: "password", timestamp: S - 301 }] }), token({ iat: S }), undefined, token({ amr: [{ method: "recovery", timestamp: S }] })]) {
      const { next, res } = run(value);
      expect(next).not.toHaveBeenCalled();
      expect(res.status).toHaveBeenCalledWith(403);
      expect(res.json).toHaveBeenCalledWith({ code: "recent_sign_in_required", detail: "Sign in again to continue." });
    }
  });

  it("fails closed when requireMfaIfEnrolled did not run first", () => {
    const { next, res } = run(token({ aal: "aal1", amr: [{ method: "password", timestamp: S }] }), null);
    expect(next).toHaveBeenCalledWith(expect.any(Error));
    expect(res.status).not.toHaveBeenCalled();
  });
});
