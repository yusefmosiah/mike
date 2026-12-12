import assert from "node:assert/strict";
import { test } from "node:test";

import { DEFAULT_SERVER_URL, serverUrlFromEnv } from "./write-www.mjs";

// capacitor.config.ts reads process.env when it is loaded; each load gets a
// fresh copy so the environment of one case does not leak into the next.
let loads = 0;
async function capacitorServerUrl(env) {
  const saved = { APP_SERVER_URL: process.env.APP_SERVER_URL, MIKE_SERVER_URL: process.env.MIKE_SERVER_URL };
  for (const key of Object.keys(saved)) {
    if (env[key] === undefined) delete process.env[key];
    else process.env[key] = env[key];
  }
  try {
    const { default: config } = await import(`../capacitor.config.ts?load=${(loads += 1)}`);
    return config.server.url;
  } finally {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
}

const CASES = [
  ["neither set: the default", {}, DEFAULT_SERVER_URL],
  ["the older MIKE_SERVER_URL alone still works", { MIKE_SERVER_URL: "https://old.example/" }, "https://old.example"],
  ["APP_SERVER_URL alone", { APP_SERVER_URL: "https://new.example" }, "https://new.example"],
  ["both: APP_SERVER_URL wins", { APP_SERVER_URL: "https://new.example", MIKE_SERVER_URL: "https://old.example" }, "https://new.example"],
  ["an empty APP_SERVER_URL falls back", { APP_SERVER_URL: "", MIKE_SERVER_URL: "https://old.example" }, "https://old.example"],
];

for (const [name, env, expected] of CASES) {
  test(`server URL, ${name}`, async () => {
    assert.equal(serverUrlFromEnv(env), expected);
    assert.equal(await capacitorServerUrl(env), expected);
  });
}

test("a value that is not a URL is refused", () => {
  assert.throws(() => serverUrlFromEnv({ APP_SERVER_URL: "not a url" }));
});
