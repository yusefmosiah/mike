// The standard's ML-KEM-768 vectors and the handshake vectors, run inside the
// WebAssembly build (under Node).
import test from 'node:test';
import assert from 'node:assert/strict';
import { kat, json } from './load.mjs';

const W = kat();
const lc = (s) => (s ?? '').toLowerCase();
const g768 = (f) => f.testGroups.filter((g) => g.parameterSet === 'ML-KEM-768');

test('NIST ACVP ML-KEM-768 key generation', () => {
  let n = 0;
  for (const g of g768(json('vectors/nist/key-gen.json'))) for (const t of g.tests) {
    assert.equal(W.kat_kem_keygen(lc(t.d) + lc(t.z)), lc(t.ek) + ':' + lc(t.dk), `tcId ${t.tcId}`);
    n++;
  }
  assert.equal(n, 25);
});

test('NIST ACVP ML-KEM-768 encapsulation, decapsulation and key checks', () => {
  const n = { encapsulation: 0, decapsulation: 0, encapsulationKeyCheck: 0, decapsulationKeyCheck: 0 };
  for (const g of g768(json('vectors/nist/encap-decap.json'))) for (const t of g.tests) {
    const id = `tcId ${t.tcId}`;
    if (g.function === 'encapsulation') assert.equal(W.kat_kem_encaps(lc(t.ek), lc(t.m)), lc(t.c) + ':' + lc(t.k), id);
    else if (g.function === 'decapsulation') assert.equal(W.kat_kem_decaps_expanded(lc(t.dk), lc(t.c)), lc(t.k), id);
    else if (g.function === 'encapsulationKeyCheck') assert.equal(W.kat_kem_encaps(lc(t.ek), '00'.repeat(32)) !== '', t.testPassed, id);
    else if (g.function === 'decapsulationKeyCheck') assert.equal(W.kat_kem_decaps_expanded(lc(t.dk), '00'.repeat(1088)) !== '', t.testPassed, id);
    else assert.fail(`unknown function ${g.function}`);
    n[g.function]++;
  }
  assert.deepEqual(n, { encapsulation: 25, decapsulation: 10, encapsulationKeyCheck: 10, decapsulationKeyCheck: 10 });
});

test('Wycheproof ML-KEM-768 (four files)', () => {
  // Valid matched and invalid refused, per file, against each file's own labels.
  const n = {};
  const check = (file, t, got, want) => {
    const c = (n[file] ??= { valid: 0, refused: 0 });
    if (t.result === 'valid') { assert.equal(got, want, `${file} tcId ${t.tcId}`); c.valid++; }
    else { assert.equal(got, '', `${file} tcId ${t.tcId} must be refused`); c.refused++; }
  };
  for (const g of json('vectors/wycheproof/mlkem_768_test.json').testGroups) for (const t of g.tests) {
    if (t.result === 'valid') assert.equal(W.kat_kem_keygen(t.seed).split(':')[0], t.ek, `tcId ${t.tcId}`);
    check('mlkem_768_test', t, W.kat_kem_decaps_seed(t.seed, t.c), t.K);
  }
  for (const g of json('vectors/wycheproof/mlkem_768_keygen_seed_test.json').testGroups) for (const t of g.tests) check('mlkem_768_keygen_seed_test', t, W.kat_kem_keygen(t.seed), t.ek + ':' + t.dk);
  for (const g of json('vectors/wycheproof/mlkem_768_encaps_test.json').testGroups) for (const t of g.tests) check('mlkem_768_encaps_test', t, W.kat_kem_encaps(t.ek, t.m), t.c + ':' + t.K);
  for (const g of json('vectors/wycheproof/mlkem_768_semi_expanded_decaps_test.json').testGroups) for (const t of g.tests) check('mlkem_768_semi_expanded_decaps_test', t, W.kat_kem_decaps_expanded(t.dk, t.c), t.K);
  assert.deepEqual(n, {
    mlkem_768_test: { valid: 161, refused: 40 },
    mlkem_768_keygen_seed_test: { valid: 100, refused: 0 },
    mlkem_768_encaps_test: { valid: 133, refused: 132 },
    mlkem_768_semi_expanded_decaps_test: { valid: 3, refused: 6 },
  });
});

for (const file of ['rust.json', 'go.json', 'wrappers.json']) {
  test(`positive handshake vectors made by ${file.split('.')[0]} recompute`, () => {
    const vs = json(`vectors/handshake/${file}`);
    for (const [i, v] of vs.entries()) {
      const { out, ...input } = v;
      const got = W.kat_handshake(JSON.stringify(input));
      assert.notEqual(got, '', `vector ${i} refused`);
      assert.deepEqual(JSON.parse(got).out, out, `vector ${i}`);
    }
    assert.equal(vs.length, 8);
  });
}

test('negative handshake vectors have their expected outcomes', () => {
  const vs = json('vectors/handshake/negative.json');
  for (const v of vs) assert.equal(W.kat_negative(JSON.stringify(v)), v.expect, v.name);
  assert.equal(vs.length, 22);
});
