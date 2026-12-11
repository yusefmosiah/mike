import { describe, expect, it } from "vitest";
import { openReauthSecret, sealReauthSecret } from "../matrixIdentity.secrets";

const SECRET = "s".repeat(40);
const binding = {
  accountId: "33333333-3333-4333-8333-333333333333",
  ownerUserId: "11111111-1111-4111-8111-111111111111",
  serverName: "home-a.test",
  localpart: "pabcdefghijklmnopqrst",
};

describe("re-authentication secret at rest", () => {
  it("round-trips, and the stored form does not contain the password", () => {
    const sealed = sealReauthSecret(SECRET, "the-password", binding);
    expect(JSON.stringify(sealed)).not.toContain("the-password");
    expect(Buffer.from(sealed.reauth_secret_iv, "base64")).toHaveLength(12);
    expect(Buffer.from(sealed.reauth_secret_tag, "base64")).toHaveLength(16);
    expect(openReauthSecret(SECRET, sealed, binding)).toBe("the-password");
  });

  it("uses a fresh IV each time", () => {
    const a = sealReauthSecret(SECRET, "same", binding);
    const b = sealReauthSecret(SECRET, "same", binding);
    expect(a.reauth_secret_iv).not.toBe(b.reauth_secret_iv);
    expect(a.reauth_secret_ciphertext).not.toBe(b.reauth_secret_ciphertext);
  });

  it("is bound to its row: another account, owner, home or localpart cannot open it", () => {
    const sealed = sealReauthSecret(SECRET, "the-password", binding);
    for (const patch of [
      { accountId: "44444444-4444-4444-8444-444444444444" },
      { ownerUserId: "22222222-2222-4222-8222-222222222222" },
      { serverName: "home-b.test" },
      { localpart: "pzzzzzzzzzzzzzzzzzzzz" },
    ]) {
      expect(openReauthSecret(SECRET, sealed, { ...binding, ...patch })).toBeNull();
    }
  });

  it("does not open under another deployment secret, or when tampered with", () => {
    const sealed = sealReauthSecret(SECRET, "the-password", binding);
    expect(openReauthSecret("t".repeat(40), sealed, binding)).toBeNull();
    const flipped = Buffer.from(sealed.reauth_secret_ciphertext, "base64");
    flipped[0] ^= 1;
    expect(openReauthSecret(SECRET, { ...sealed, reauth_secret_ciphertext: flipped.toString("base64") }, binding)).toBeNull();
  });

  it("answers null for a row that holds no secret", () => {
    expect(
      openReauthSecret(SECRET, { reauth_secret_ciphertext: null, reauth_secret_iv: null, reauth_secret_tag: null }, binding),
    ).toBeNull();
  });
});
