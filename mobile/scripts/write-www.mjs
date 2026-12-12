// Writes www/server.js: the server URL the offline page retries, the same
// one capacitor.config.ts loads (APP_SERVER_URL, or the older MIKE_SERVER_URL
// that existing builds set; default staging).
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

export const DEFAULT_SERVER_URL = "https://choir-ip.com";

/**
 * The server the app loads. APP_SERVER_URL is the name to use; MIKE_SERVER_URL
 * keeps working for the builds and scripts that already set it, and loses to
 * APP_SERVER_URL when both are set. capacitor.config.ts repeats this (it is
 * compiled on its own by the Capacitor CLI); server-url.test.mjs keeps the two
 * in step.
 */
export function serverUrlFromEnv(env) {
  const url = (env.APP_SERVER_URL || env.MIKE_SERVER_URL || DEFAULT_SERVER_URL).replace(/\/+$/, "");
  new URL(url); // refuse anything that is not a URL
  return url;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const url = serverUrlFromEnv(process.env);
  writeFileSync(new URL("../www/server.js", import.meta.url), `window.APP_SERVER_URL = ${JSON.stringify(url)};\n`);
  console.log(`www/server.js -> ${url}`);
}
