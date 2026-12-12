/**
 * Which network address Sentry receives with an error report. True on main
 * today and after the /monitoring tunnel stops forwarding request headers
 * (branch fix/sentry-tunnel-headers): change only this line when the
 * wording is updated for that fix (docs/privacy-inventory.md).
 */
export const SENTRY_ADDRESS_SENTENCE =
    "Sentry receives the network address of the device that caused the report: from the Word add-in directly, and from the browser app through this server, which passes your address on. Reports from the server itself carry this server's address.";
