// The reset sink: one Matrix account per home, created by the bridge and
// owned by no one, whose only use is closing identity-reset sessions
// (matrixIdentity.reset.ts).
//
// Synapse keeps an interactive-auth session usable for 48 hours after it was
// opened, and a completed stage stays completed: after a reset, anyone with
// the person's access token and the session id could replace the person's
// identity again, with any keys, as often as they liked. Synapse stores a
// completed stage per session and stage type and a later completion
// REPLACES it (an upsert). So the backend completes the password stage of
// that session once more, for this account. From then on the stage belongs
// to the sink, and the person's own upload with the session is refused
// ("Invalid auth"): the session is dead. Shown on the harness.
//
// The sink is an ordinary non-admin account, registered like a person's,
// with a random localpart of the same form, a password the backend keeps
// sealed as it keeps a person's, and no device (its registration device is
// logged out at once). Its row has kind `reset_sink` and no owner; the
// database keeps it to one per home, refuses it an owner, a reset history or
// a reset session. The bridge never mints a login token for it (minting looks
// rows up by owner and refuses any row that is not a person's). Whoever holds
// the login signing key can mint one regardless and sign in as the sink;
// that lets them upload the sink's own cross-signing keys, nobody else's,
// and later resets still work (docs/matrix-identity.md, "Closing the
// session").
import { randomUUID } from "node:crypto";
import { internalFailure, ok, type ServiceResult } from "../../lib/serviceResult";
import { homeserverFailure, type Bridge } from "./matrixIdentity.context";
import { openReauthSecret, sealReauthSecret } from "./matrixIdentity.secrets";
import { matrixUserId, newPersonLocalpart, newReauthPassword, secretBinding, type MatrixAccountRow } from "./matrixIdentity.shared";

export interface ResetSink {
  userId: string;
  password: string;
}

/** The home's reset sink, created and registered on first use. */
export async function resetSink(b: Bridge): Promise<ServiceResult<ResetSink>> {
  const secret = b.config.reauthEncryptionSecret;
  if (!secret) return internalFailure(new Error("reset sink needs the re-authentication encryption secret"));

  let row: MatrixAccountRow | null = null;
  for (let tries = 0; tries < 3 && !row; tries += 1) {
    const found = await b.store.findSink(b.config.serverName);
    if (!found.ok) return internalFailure(found.error);
    if (found.data) {
      row = found.data;
      break;
    }
    const id = randomUUID();
    const localpart = newPersonLocalpart();
    const sealed = sealReauthSecret(secret, newReauthPassword(), {
      accountId: id,
      ownerUserId: "",
      serverName: b.config.serverName,
      localpart,
    });
    const inserted = await b.store.insertSink({ id, serverName: b.config.serverName, localpart, sealed });
    if (!inserted.ok) return internalFailure(inserted.error);
    if (inserted.data !== "duplicate") row = inserted.data;
  }
  if (!row) return internalFailure(new Error("reset sink row not found or created"));

  const password = openReauthSecret(secret, row, secretBinding(row));
  if (password === null) {
    b.log("ALERT the reset sink's stored password does not decrypt; identity-reset sessions cannot be closed", { account_id: row.id });
    return internalFailure(new Error("reset sink password does not decrypt"));
  }

  if (row.state === "provisioning") {
    const registered = await b.homeserver.registerUser({ localpart: row.localpart, password });
    if (registered.ok) {
      // The sink never needs a device.
      const out = await b.homeserver.logout(registered.data.accessToken);
      if (!out.ok) {
        const removed = await b.homeserver.deleteDevices(registered.data.userId, [registered.data.deviceId]);
        if (!removed.ok) return homeserverFailure("sink_logout", removed.failure);
      }
    } else if (registered.failure.kind !== "user_in_use") {
      // user_in_use: a concurrent first use registered it with this same
      // stored password. Were it anyone else's, the stage submission would
      // be refused as a wrong password, which raises an alert.
      return homeserverFailure("sink_register", registered.failure);
    }
    const active = await b.store.markSinkActive(row.id, b.now());
    if (!active.ok) return internalFailure(active.error);
  } else if (row.state !== "active") {
    return internalFailure(new Error(`reset sink is ${row.state}`));
  }
  return ok({ userId: matrixUserId(row.localpart, row.server_name), password });
}
