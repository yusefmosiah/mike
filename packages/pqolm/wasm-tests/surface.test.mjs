// The shipped WebAssembly surface: exactly these exports, none of them a
// known-answer entry point and none a classical Olm path.
import test from 'node:test';
import assert from 'node:assert/strict';
import { shipped, kat } from './load.mjs';

test('the shipped build exports only the handshake surface', () => {
  const names = Object.keys(shipped()).sort();
  assert.deepEqual(names, ['PqAccount', 'PqPendingInbound', 'PqSession', 'algorithm', 'derivation_label', 'kem_key_algorithm', 'room_algorithm']);
  const methods = (cls) => Object.getOwnPropertyNames(cls.prototype).filter((m) => m !== 'constructor' && !m.startsWith('__')).sort();
  const W = shipped();
  assert.deepEqual(methods(W.PqAccount), [
    'commit_inbound', 'create_inbound', 'create_outbound', 'curve25519_key', 'device_keys', 'ed25519_key', 'free',
    'generate_kem_prekey', 'generate_one_time_key', 'kem_prekeys_held', 'retire_after_restore', 'retire_kem_prekey', 'rotate_reusable_keys',
  ]);
  // A pending exchange shows what it will be and nothing else: no plaintext
  // until it is committed.
  assert.deepEqual(methods(W.PqPendingInbound), ['free', 'record', 'session_id']);
  assert.deepEqual(methods(W.PqSession), [
    'decrypt', 'encrypt', 'first_plaintext', 'free', 'record', 'session_id', 'used_fallback_key', 'used_last_resort',
  ]);
  for (const n of [...names, ...methods(W.PqAccount), ...methods(W.PqPendingInbound), ...methods(W.PqSession)]) {
    assert.doesNotMatch(n, /kat|stock|classical|megolm|backup|dehydrat/i, n);
  }
});

test('the device object lists no classical algorithm', () => {
  const dk = JSON.parse(new (shipped().PqAccount)('@a:x', 'A').device_keys());
  assert.deepEqual(dk.algorithms, ['x.olm-mlkem768.v3', 'x.megolm.v1.aes-sha2.olm-mlkem768']);
});

test('the known-answer build is a separate build', () => {
  assert.equal(typeof kat().kat_handshake, 'function');
  assert.equal(typeof shipped().kat_handshake, 'undefined');
});
