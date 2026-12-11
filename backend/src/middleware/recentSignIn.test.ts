import { describe, expect, it, vi } from "vitest";
import { lastAuthenticatedAt, requireRecentSignIn, RECENT_SIGN_IN_SECONDS } from "./recentSignIn";

const NOW = Date.parse("2026-12-11T10:00:00.000Z");
const seconds = (ms: number) => Math.floor(ms / 1000);

function token(claims: Record<string, unknown>): string {
  const part = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
  return `${part({ alg: "HS256" })}.${part(claims)}.signature`;
}

function run(tokenValue: unknown) {
  const res = { locals: { token: tokenValue }, status: vi.fn(), json: vi.fn() };
  res.status.mockReturnValue(res);
  const next = vi.fn();
  requireRecentSignIn(RECENT_SIGN_IN_SECONDS, () => NOW)({} as never, res as never, next);
  return { res, next };
}

describe("lastAuthenticatedAt", () => {
  it("takes the newest amr timestamp", () => {
    expect(
      lastAuthenticatedAt(
        token({ amr: [{ method: "password", timestamp: 100 }, { method: "totp", timestamp: 300 }, { method: "otp", timestamp: 200 }] }),
      ),
    ).toBe(300);
  });

  it("is null without a usable amr claim", () => {
    for (const value of ["", "garbage", token({}), token({ amr: "x" }), token({ amr: [{ method: "password" }] }), token({ iat: 100 })]) {
      expect(lastAuthenticatedAt(value)).toBeNull();
    }
  });
});

describe("requireRecentSignIn", () => {
  it("lets through a sign-in within five minutes", () => {
    const { next, res } = run(token({ amr: [{ method: "password", timestamp: seconds(NOW) - 299 }] }));
    expect(next).toHaveBeenCalledOnce();
    expect(res.status).not.toHaveBeenCalled();
  });

  it("counts an MFA verification as a fresh authentication", () => {
    const { next } = run(token({ amr: [{ method: "password", timestamp: seconds(NOW) - 86_400 }, { method: "totp", timestamp: seconds(NOW) - 10 }] }));
    expect(next).toHaveBeenCalledOnce();
  });

  it("refuses an older sign-in, a missing claim, a missing token and a time far in the future", () => {
    for (const value of [
      token({ amr: [{ method: "password", timestamp: seconds(NOW) - 301 }] }),
      token({ iat: seconds(NOW) }),
      undefined,
      token({ amr: [{ method: "password", timestamp: seconds(NOW) + 3_600 }] }),
    ]) {
      const { next, res } = run(value);
      expect(next).not.toHaveBeenCalled();
      expect(res.status).toHaveBeenCalledWith(403);
      expect(res.json).toHaveBeenCalledWith({ code: "recent_sign_in_required", detail: "Sign in again to continue." });
    }
  });
});
