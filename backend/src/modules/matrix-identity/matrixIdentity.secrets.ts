// Encryption at rest for the re-authentication password.
//
// Storing it at all is the D-IDENTITY-RESET default ("allowed"): the
// identity-reset flow (a later package) releases it, after a fresh sign-in,
// so the person's new device can replace their cross-signing identity. With
// MATRIX_IDENTITY_RESET=off nothing reaches this file: the password is
// generated, used for registration and dropped.
//
// The scheme is the backend's existing one for stored secrets (user API keys
// in modules/user/user.apiKeyStore.ts, connector credentials in
// lib/mcp/client.ts, auth hand-off tickets in lib/authHandoff.ts): AES-256-GCM
// under a key derived with scrypt from a dedicated deployment secret, a fresh
// 96-bit IV per value, IV and tag stored beside the ciphertext. Like the
// hand-off tickets it binds the ciphertext to its row with associated data,
// so a value copied into another row (another person, another localpart)
// fails to decrypt. The deployment secret is MATRIX_REAUTH_ENCRYPTION_SECRET,
// used for nothing else.
import crypto from "node:crypto";

const CONTEXT = "matrix-reauth-secret-v1";

export interface SealedSecret {
  reauth_secret_ciphertext: string;
  reauth_secret_iv: string;
  reauth_secret_tag: string;
}

export interface SecretBinding {
  accountId: string;
  ownerUserId: string;
  serverName: string;
  localpart: string;
}

// scrypt is deliberately slow; the secret is fixed for the process, so the
// derived key is cached per secret (as user.apiKeyStore.ts does).
const derivedKeys = new Map<string, Buffer>();

function key(secret: string): Buffer {
  const cached = derivedKeys.get(secret);
  if (cached) return cached;
  const derived = crypto.scryptSync(secret, CONTEXT, 32);
  derivedKeys.set(secret, derived);
  return derived;
}

function associatedData(binding: SecretBinding): Buffer {
  return Buffer.from(
    [CONTEXT, binding.accountId, binding.ownerUserId, binding.serverName, binding.localpart].join("\0"),
    "utf8",
  );
}

export function sealReauthSecret(secret: string, value: string, binding: SecretBinding): SealedSecret {
  const iv = crypto.randomBytes(12);
  const cipher = crypto.createCipheriv("aes-256-gcm", key(secret), iv);
  cipher.setAAD(associatedData(binding));
  const ciphertext = Buffer.concat([cipher.update(value, "utf8"), cipher.final()]);
  return {
    reauth_secret_ciphertext: ciphertext.toString("base64"),
    reauth_secret_iv: iv.toString("base64"),
    reauth_secret_tag: cipher.getAuthTag().toString("base64"),
  };
}

/** The password, or null when the row holds none or it does not decrypt under this secret and binding. */
export function openReauthSecret(
  secret: string,
  sealed: { reauth_secret_ciphertext: string | null; reauth_secret_iv: string | null; reauth_secret_tag: string | null },
  binding: SecretBinding,
): string | null {
  if (!sealed.reauth_secret_ciphertext || !sealed.reauth_secret_iv || !sealed.reauth_secret_tag) return null;
  try {
    const decipher = crypto.createDecipheriv("aes-256-gcm", key(secret), Buffer.from(sealed.reauth_secret_iv, "base64"));
    decipher.setAAD(associatedData(binding));
    decipher.setAuthTag(Buffer.from(sealed.reauth_secret_tag, "base64"));
    return Buffer.concat([
      decipher.update(Buffer.from(sealed.reauth_secret_ciphertext, "base64")),
      decipher.final(),
    ]).toString("utf8");
  } catch {
    return null;
  }
}
