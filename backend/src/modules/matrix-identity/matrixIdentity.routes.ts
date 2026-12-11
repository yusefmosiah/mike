// HTTP layer for the chat identity bridge, mounted at /matrix.
//
//   GET  /matrix/account  whether chat sign-in is available, and the caller's account state
//   POST /matrix/session  make sure the caller's Matrix account exists, then return
//                         { homeserver_base_url, server_name, user_id, login_token, expires_in }
//
// Both are for the signed-in caller only (requireAuth; cookie requests from
// an untrusted origin are refused there). The session also needs MFA when
// the person has enrolled it, like the other sensitive routes, and is rate
// limited per account. Nothing in a request names the account: the body,
// query and headers are not read, so no input can steer which localpart a
// token is minted for. Responses are no-store; nothing here logs a token.
// While the bridge is switched off or not fully configured, the session
// route answers 404 chat_identity_unavailable and does nothing else.

import { Router, type NextFunction, type Request, type Response } from "express";
import rateLimit from "express-rate-limit";
import { requireAuth, requireMfaIfEnrolled } from "../../middleware/auth";
import { asyncRoute, routerErrorHandler } from "../../middleware/asyncRoute";
import { createDb } from "../../lib/db";
import { envInt } from "../../lib/runtimeConfig";
import { sendServiceFailure } from "../../lib/serviceResult";
import { createMatrixSession, getMatrixAccount, readyMatrixIdentityConfig } from "./matrixIdentity.service";

export const matrixIdentityRouter = Router();

function noStore(_req: Request, res: Response, next: NextFunction): void {
  res.setHeader("Cache-Control", "no-store");
  next();
}

// Inert while off: refuse before the MFA lookup or the limiter does any work.
function requireEnabled(_req: Request, res: Response, next: NextFunction): void {
  if (!readyMatrixIdentityConfig()) {
    res.status(404).json({
      code: "chat_identity_unavailable",
      detail: "Chat sign-in is not available on this server.",
    });
    return;
  }
  next();
}

// Per account, after authentication: each session mints a token that signs
// in as a new device, so minting is kept rare.
const sessionLimiter = rateLimit({
  windowMs: 60_000,
  max: envInt("RATE_LIMIT_MATRIX_SESSION_MAX", 10),
  standardHeaders: true,
  legacyHeaders: false,
  keyGenerator: (_req, res) => `matrix-session:${String(res.locals.userId)}`,
  message: { detail: "Too many requests. Please try again later." },
});

matrixIdentityRouter.get(
  "/account",
  noStore,
  requireAuth,
  asyncRoute(async (_req, res) => {
    const result = await getMatrixAccount(createDb(), { userId: res.locals.userId as string });
    if (!result.ok) return void sendServiceFailure(res, result);
    res.json(result.data);
  }),
);

matrixIdentityRouter.post(
  "/session",
  noStore,
  requireAuth,
  requireEnabled,
  // Per-account limit before the MFA check (as computers' deviceLimiter runs
  // before requireDevice): a flood is turned away before it costs an MFA
  // lookup. It needs requireAuth's user id, so it cannot go earlier.
  sessionLimiter,
  requireMfaIfEnrolled,
  asyncRoute(async (_req, res) => {
    const result = await createMatrixSession(createDb(), {
      userId: res.locals.userId as string,
      // requireAuth sets userEmail only for a confirmed address.
      emailConfirmed: Boolean(res.locals.userEmail),
    });
    if (!result.ok) return void sendServiceFailure(res, result);
    res.json(result.data);
  }),
);

matrixIdentityRouter.use(routerErrorHandler("[matrix-identity]"));
