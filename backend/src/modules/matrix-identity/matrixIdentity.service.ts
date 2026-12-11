// Facade for the chat identity bridge: one Matrix account on this install's
// homeserver per person, and short-lived login tokens for it.
//
//   matrixIdentity.session.ts    — the account view and the session (provision + mint)
//   matrixIdentity.provision.ts  — the provisioning state machine
//   matrixIdentity.homeserver.ts — the homeserver calls made with the bridge's credentials
//   matrixIdentity.tokens.ts     — ES256 login tokens
//   matrixIdentity.secrets.ts    — the encrypted re-authentication password
//   matrixIdentity.store.ts      — public.matrix_accounts
//
// See docs/matrix-identity.md for what the bridge holds and what that allows.

export {
  createMatrixSession,
  getMatrixAccount,
  readyMatrixIdentityConfig,
} from "./matrixIdentity.session";
