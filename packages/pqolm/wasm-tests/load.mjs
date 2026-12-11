// Loads the two WebAssembly builds that verify.sh makes with wasm-pack (both
// with `--features wasm`, which compiles the exports):
// the shipped surface (target/wasm/node) and the known-answer build
// (target/wasm/kat-node, `--features kat`).
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
export const root = path.resolve(here, '..');
const require = createRequire(import.meta.url);
const load = (dir) => {
  const file = path.join(root, 'target', 'wasm', dir, 'pqolm.js');
  if (!fs.existsSync(file)) throw new Error(`${file} is missing: run verify.sh (it builds it with wasm-pack)`);
  return require(file);
};
export const shipped = () => load('node');
export const kat = () => load('kat-node');
export const json = (rel) => JSON.parse(fs.readFileSync(path.join(root, rel), 'utf8'));
