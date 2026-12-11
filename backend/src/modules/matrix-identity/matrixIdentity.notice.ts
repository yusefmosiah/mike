// The email notice every identity reset sends to the account's own address
// (decision D-IDENTITY-RESET: "audited and emailed"). It is what tells a
// person about a reset they did not start.
//
// The repository has no outbound email facility yet: GoTrue sends only its
// own sign-in, confirmation and recovery messages, and nothing else in the
// backend sends mail (modules/orgs/orgs.routes.ts says the same for
// invitations). Rather than authorise resets without the notice, the reset
// asks this port first and is refused while it is not configured
// (`identity_reset_not_configured`), and a configured sender must accept the
// notice before the reset goes ahead. Wiring a real sender is an owner
// decision (which provider, which sender address); this file is where it
// plugs in. Until then the production sender is the unconfigured one.
//
// A notice carries the account id and the time only. The sender looks up
// the confirmed address itself and never logs it.

export interface ResetNotice {
  /** The account whose chat identity reset was authorised. */
  userId: string;
  at: Date;
}

export interface ResetNoticeSender {
  /** False while no outbound email is configured: resets are then refused. */
  readonly configured: boolean;
  /** True once the notice has been accepted for delivery. */
  send(notice: ResetNotice): Promise<boolean>;
}

const UNCONFIGURED: ResetNoticeSender = {
  configured: false,
  async send() {
    return false;
  },
};

/** The deployment's sender: none is configured in this repository yet. */
export function resetNoticeSender(): ResetNoticeSender {
  return UNCONFIGURED;
}

/** The text of the notice, for whichever sender is wired. Free of the product name. */
export function resetNoticeText(at: Date): { subject: string; body: string } {
  const when = at.toISOString().replace("T", " ").replace(/\.\d+Z$/, " UTC");
  return {
    subject: "Your chat identity was reset",
    body:
      `Your chat identity was reset on ${when}, after a recent sign-in to your account.\n\n` +
      "Your contacts will be asked to accept your new identity before they can exchange messages with you again.\n\n" +
      "If you did not do this, sign in, change your password, sign out of chat everywhere, and contact your administrator.",
  };
}
