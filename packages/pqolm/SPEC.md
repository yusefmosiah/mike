# A hybrid session set-up for Olm: X25519 with ML-KEM-768 (specification, revision 3, 2026-12-11)

Standing: undecided | kind: wanted | settled-by: an independent audit of this page and of code written to it

This page specifies how two Matrix devices agree the first keys of an
Olm session using three X25519 agreements and one ML-KEM-768
encapsulation, so that a recorded exchange stays secret from an
attacker who later has a quantum computer. It is written to be checked
by an auditor and to be implemented a second time from the page alone.

**What this is and is not.** It is the specification asked for in the
review of the first experiment (appendix O of the go-choir research
`docs/research/postquantum-2026-12-09/`, items 1 to 3). Code written to
this page is in this package (`packages/pqolm/`) and its tests run; it
is not built into a product, not reviewed line by line, and not
audited. The argument for the design, and what is only assumed, is in
appendix T (go-choir repository, `docs/research/chat-protocol-2026-12-09/appendix-t-handshake-analysis.md`), written
for revision 2; revision 3 changes only what section 0 lists.
The words MUST, MUST NOT and MAY are used as in RFC 2119.

Revision 1 was the first experiment (appendix S, go-choir repository, `docs/research/chat-protocol-2026-12-09/appendix-s-hybrid-handshake-experiment.md`).
Revision 2 differs in the key derivation, so the two do not
interoperate and carry different names. Revision 2.1 took in the
second design review (go-choir
`docs/research/postquantum-2026-12-09/appendix-p-handshake-spec-review.md`):
five blocking changes, all where the handshake meets the client
(sections 1, 9, 11, 12 and 13), and none to sections 4, 6, 7 or 8.
Revision 3 takes one of the two items that review left open, binding
the Curve25519 fallback flag, which changes section 7 and so takes new
names (section 0). The other open item is in section 16.

**Where this copy lives.** This file is revision 3 and is the
authority for `packages/pqolm/`. Revision 2.1 stays unchanged in the
go-choir repository at `docs/design/hybrid-olm-handshake-spec-2026-12-09.md`.

## 0. Change note: revision 3 (2026-12-11), against revision 2.1

What changed, exactly:

1. **The Curve25519 fallback flag `FB` is bound** into the key
   derivation (section 7), as one byte directly after `OTK_B`, the key
   it describes: `... ‖ EK_A ‖ OTK_B ‖ FB ‖ LP("x.mlkem768") ‖ ...`.
   The initiator takes `FB` from the signed Curve25519 object's
   `fallback` member (step 6.5, which now also requires that member, if
   present, to be a boolean); the responder takes it from its own record
   of which keys are its fallback keys (step 9.6), never from the
   message. This is the same rule `LR` already followed.
2. **New names**, because section 7 changed and section 2 says any change
   to sections 4, 6, 7 or 8 takes a new session algorithm and a new
   label: the session algorithm is `x.olm-mlkem768.v3` (was
   `x.olm-mlkem768.v2`) and the derivation label is
   `x.olm-mlkem768.v3 root and chain` (still 32 bytes; was
   `x.olm-mlkem768.v2 root and chain`). Nothing derived under the old
   label equals anything derived under the new one, and a device of
   this revision neither lists nor accepts `x.olm-mlkem768.v2`.
3. **Unchanged names**: the prekey algorithm `x.mlkem768` (the signed
   prekey object of section 4.3 is unchanged), the room algorithm
   `x.megolm.v1.aes-sha2.olm-mlkem768` (section 12), and the `x.kem`
   content member (section 8). Revision 2 was never deployed, so no
   room or stored session carries the old session algorithm.
4. **Consequences elsewhere on the page**: step 9.11 deletes `OTK_B`
   only if `FB` is 0; the session record (section 13) also holds `FB`;
   section 11's last point now covers both flags; section 14 prints a new
   vector and the published set now includes negative vectors; section
   16 no longer lists the fallback flag.

Why: the second design review (its item N6) found the ML-KEM
last-resort flag bound and the Curve25519 fallback status not, and
asked to bind both or neither. Neither is needed for secrecy; binding
both makes the derivation symmetric and lets the session record say
truthfully which reusable keys an exchange used, with no clock and so
no clock-skew failure. The review's other open item, a signed
freshness time on prekeys, is deferred (section 16).

## 1. Goals

1. **Secrecy against an attacker who only records.** Someone who
   records an exchange between two honest devices, and never takes
   part, learns the session's first keys only by breaking both X25519
   and ML-KEM-768. This says nothing about an attacker who takes part:
   see "What the device store must have established" below.
2. **Nothing weaker than Olm.** Against an attacker without a quantum
   computer, every property of Olm's own set-up is kept.
3. **Fail closed.** No input reaches a secret computation before every
   check on it has passed; no failure leaves a half-made session or
   spends a key; there is no path to a session without ML-KEM.
4. **Everything named is bound.** Who is talking, with which keys,
   under which algorithm and which prekey, is fixed into the keys.

Not goals. Authentication is classical (Ed25519 and X25519): an
attacker with a quantum computer at the time of the exchange can
impersonate a device. The ratchet after the set-up is Olm's, classical;
recovery after a compromise is not post-quantum. Megolm is unchanged.
**What the device store must have established.** This protocol proves
that a session is with the holder of the keys in a device object. It
does not prove whose device that is. A home can add a device of its
own to a user's list, and a client that shares a room key with every
listed device hands that device the key with nothing broken. So a
client MUST pass to section 6 or 9 only a device object that its
device store holds as: signed by the user's own cross-signing identity
(Matrix's self-signing key), where that identity is either verified by
the local user or pinned at first sight with a change shown to the
local user. A device that fails this is not sent to and not accepted
from. Without this, goal 1 holds only against a recorder.

## 2. Primitives, notation, identifiers

| Name | Meaning |
| --- | --- |
| `X25519(k, P)` | RFC 7748. An all-zero result MUST be rejected |
| ML-KEM-768 | FIPS 203 (August 2024). Encapsulation key 1,184 bytes, ciphertext 1,088 bytes, shared secret 32 bytes, key-generation seed 64 bytes (`d ‖ z`) |
| `HKDF` | RFC 5869 with SHA-256 |
| `SHA256` | FIPS 180-4 |
| Ed25519 | RFC 8032, as Matrix signs JSON |
| `‖` | concatenation of byte strings |
| `LP(x)` | the length of `x` in bytes as two bytes, big-endian, then `x`. `x` MUST be shorter than 65,536 bytes |
| base64 | unpadded standard base64, as in Matrix |
| canonical JSON | Matrix canonical JSON (appendices of the Matrix specification) |

| Identifier | Value | Where it appears |
| --- | --- | --- |
| session algorithm | `x.olm-mlkem768.v3` | the device's `algorithms` list; `algorithm` of every key message; every stored session |
| prekey algorithm | `x.mlkem768` | the name of an ML-KEM prekey in upload and claim; inside the signed prekey; in the key derivation |
| derivation label | `x.olm-mlkem768.v3 root and chain` (32 bytes of ASCII) | first field of the key derivation's `info` |
| room cipher | `m.megolm.v1.aes-sha2` | unchanged |
| room algorithm | `x.megolm.v1.aes-sha2.olm-mlkem768` | the room's `m.room.encryption` (section 12) |
| content member | `x.kem` | the to-device content of a pre-key message (section 8) |

These are experimental names. Names for use outside an experiment are
to be assigned in the form Matrix asks for unstable identifiers, and
any change to sections 4, 6, 7 or 8 takes a new session algorithm and a
new label. The Olm session that results uses Olm's message version 4
(the full 32-byte HMAC-SHA-256 tag), never version 3 (the tag truncated
to 8 bytes).

## 3. Keys

Each device holds:

| Key | Kind | Life | Published as |
| --- | --- | --- | --- |
| `IK` identity key | X25519 | the device's life | `curve25519:<device id>` in the device object |
| `SK` signing key | Ed25519 | the device's life | `ed25519:<device id>` in the device object |
| `OTK` one-time keys | X25519 | one exchange | `signed_curve25519:<id>` in `one_time_keys`, as Matrix today |
| `FBK` fallback key | X25519 | until replaced | `signed_curve25519:<id>` in `fallback_keys`, as Matrix today |
| `PQOTK` one-time ML-KEM prekeys | ML-KEM-768 | one exchange | `x.mlkem768:<id>` in `one_time_keys` |
| `PQLR` last-resort ML-KEM prekey | ML-KEM-768 | until replaced | `x.mlkem768:<id>` in `fallback_keys`, with `"fallback": true` |

The initiator also makes, for one exchange: a base key `EK` (X25519),
the 32 bytes of encapsulation randomness, and Olm's first ratchet key.

An ML-KEM prekey's secret is its 64-byte seed. An implementation MUST
generate the seed from the system's cryptographic random source, MUST
store the seed and never an expanded decapsulation key, and MUST NOT
import a decapsulation key from anywhere else. A prekey id is a string
of at most 64 bytes, unique among the device's ML-KEM prekeys for the
device's life.

## 4. Signed objects

All three are JSON objects signed as Matrix signs JSON: the signature
is Ed25519 over the canonical JSON of the object with its `signatures`
and `unsigned` members removed, and is stored at
`signatures[<user id>]["ed25519:<device id>"]` in base64.

**4.1 Device object.** Matrix's `device_keys`, unchanged, signed by the
device's own `SK`. Its `algorithms` list contains
`x.olm-mlkem768.v3`.

**4.2 Curve25519 one-time key and fallback key.** Matrix's
`signed_curve25519` object, unchanged: `{"key": <base64>}` and, for a
fallback key, `"fallback": true`; signed by `SK`.

**4.3 ML-KEM prekey.** A new object, signed by `SK`:

```json
{
  "algorithm": "x.mlkem768",
  "user_id": "<the device's user id>",
  "device_id": "<the device's id>",
  "key_id": "<the prekey id>",
  "key": "<base64 of the 1,184-byte encapsulation key>",
  "fallback": true
}
```

`fallback` is present, and true, only on a last-resort prekey. The
object is published under the name `x.mlkem768:<key_id>`. Because the
signed bytes name the algorithm, the user, the device and the id, a
signature made for one purpose cannot be offered for another: a signed
Curve25519 key has no `algorithm` member and fails 6.3, and a prekey
signed for one device or id fails for any other.

## 5. Publishing and claiming

A device uploads its objects with Matrix's key upload: one-time
Curve25519 keys and one-time ML-KEM prekeys in `one_time_keys`, the
Curve25519 fallback key and the last-resort ML-KEM prekey in
`fallback_keys`. It keeps a supply of both one-time kinds and replaces
both reusable keys periodically and soon after either has been used.

An initiator claims one `signed_curve25519` key and one `x.mlkem768`
prekey for the target device with Matrix's key claim. A home that has
run out of one-time keys of a kind returns the device's reusable key of
that kind, as Matrix does for fallback keys today.

The home is not trusted for any of this. It can refuse, withhold or
repeat keys; by section 6 it cannot substitute them.

## 6. The initiator

Inputs: the initiator's own user id, device id, `IK_A` and `SK_A`; the
target's user id `U_B` and device id `D_B`; the target's device object
taken from the initiator's device store; the claimed Curve25519 object;
the claimed ML-KEM prekey object and the id `kid` it was returned
under.

An implementation's interface MUST take these objects whole. It MUST
NOT offer a way to start this handshake from bare public keys.

The initiator performs these steps in order and stops at the first
that fails, with no session and nothing sent:

1. The device object's `user_id` equals `U_B` and its `device_id`
   equals `D_B`.
2. Its `algorithms` contains `x.olm-mlkem768.v3`. If not, the device
   cannot be sent to: there is no fallback (section 12).
3. `SK_B` is its `keys["ed25519:" + D_B]` and `IK_B` its
   `keys["curve25519:" + D_B]`; both decode as keys.
4. The device object's signature by `SK_B` verifies.
5. The Curve25519 object's signature by the same `SK_B` verifies;
   `OTK_B` is its `key`; `fallback`, if present, is a boolean. `FB` is
   1 if `fallback` is true, else 0.
6. The ML-KEM prekey object's signature by the same `SK_B` verifies.
7. Its `algorithm` is `x.mlkem768`; its `user_id` is `U_B`; its
   `device_id` is `D_B`; its `key_id` is `kid`; `fallback`, if present,
   is a boolean. `LR` is 1 if `fallback` is true, else 0.
8. Its `key` decodes to exactly 1,184 bytes, `PQPK_B`, and passes the
   encapsulation-key check of FIPS 203 section 7.2 (the modulus
   check).
9. Generate `EK_A`. Compute `DH1 = X25519(IK_A, OTK_B)`,
   `DH2 = X25519(EK_A, IK_B)`, `DH3 = X25519(EK_A, OTK_B)`; none is
   all-zero.
10. `(CT, SS) = ML-KEM-768.Encaps(PQPK_B)` with fresh randomness.
11. Derive the root key and chain key (section 7) with the initiator as
    party A and the target as party B.
12. Start an Olm session as its creator from that root key and chain
    key with a fresh ratchet key, with session keys
    (`IK_A`, `EK_A`, `OTK_B`), and erase `DH1`, `DH2`, `DH3`, `SS`, the
    encapsulation randomness and the derivation's input and output.

Steps 1 to 4 say the object is coherent, not that `SK_B` is the right
key for the person: the caller MUST pass only a device object its
device store holds for `(U_B, D_B)`, and the store's own rules decide
whether that device may be sent to at all.

## 7. The key derivation

```
ikm  = 0xFF × 32 ‖ DH1 ‖ DH2 ‖ DH3 ‖ SS
salt = 0x00 × 32
info = LP("x.olm-mlkem768.v3 root and chain")
     ‖ LP(U_A) ‖ LP(D_A) ‖ IK_A ‖ SK_A
     ‖ LP(U_B) ‖ LP(D_B) ‖ IK_B ‖ SK_B
     ‖ EK_A ‖ OTK_B ‖ FB
     ‖ LP("x.mlkem768") ‖ LP(kid) ‖ LR
     ‖ SHA256(PQPK_B) ‖ SHA256(CT)

out  = HKDF(salt, ikm, info, 64 bytes)
root key  = out[0:32]
chain key = out[32:64]
```

`U_A`, `D_A`, `U_B`, `D_B` and `kid` are the UTF-8 bytes of the
strings. `IK`, `SK`, `EK_A` and `OTK_B` are the 32-byte public keys.
`FB` and `LR` are one byte each, 0 or 1. A field behind `LP` that is
65,536 bytes or longer is refused, never truncated. Party A is always
the initiator. Every field
is either of fixed length or behind `LP`, so two different lists of
values never give the same `info`.

The root key and chain key take the places of the two halves of Olm's
`HKDF(0, S, "OLM_ROOT", 64)`. Everything after is Olm, unchanged.

## 8. What is sent

The first message, and every message until the initiator has decrypted
a reply, is an Olm pre-key message (Olm's own format, carrying `OTK_B`,
`EK_A`, `IK_A` and the inner message), sent as a to-device event of
type `m.room.encrypted` with content:

```json
{
  "algorithm": "x.olm-mlkem768.v3",
  "sender_key": "<IK_A, base64>",
  "ciphertext": { "<IK_B, base64>": { "type": 0, "body": "<pre-key message, base64>" } },
  "x.kem": { "key_id": "<kid>", "ciphertext": "<CT, base64>" }
}
```

`x.kem` accompanies every pre-key message of the session and is absent
from normal messages (`"type": 1`). Neither `kid` nor `CT` is covered
by Olm's message tag; both are fixed by the key derivation, so changing
either makes the first message fail (section 10).

The plaintext of every message is Matrix's Olm payload, with its
`sender`, `recipient`, `recipient_keys.ed25519` and `keys.ed25519`
members, and the receiver MUST check them as Matrix requires today.
They now repeat what the derivation already binds.

## 9. The responder

Inputs: the responder's own user id, device id, account and ML-KEM
prekey store; the event's sender `U_A`; its `sender_key`; the pre-key
message; `kid` and `CT` from `x.kem`.

**Which session opens a message.** A device of this protocol holds no
classical Olm session: it creates none and accepts none (section 12).
Every Olm session it stores has a record (section 13) naming the
session algorithm. An incoming message of either type, pre-key (0) or
normal (1), is given only to stored sessions whose record names
`x.olm-mlkem768.v3` and whose peer in the record is the event's sender
and `sender_key`. Whether a secret "arrived under this protocol" is
decided from the record of the session that decrypted it, never from
the event's `algorithm`, which is not signed and not covered by any
tag. A stored session without a record MUST NOT be used to decrypt.
(Olm's session id does not include the algorithm, so a lookup by id
alone would let a classical session answer a message labelled hybrid.)

If the content's `algorithm` is not `x.olm-mlkem768.v3`, the message
is not processed. If a pre-key message decrypts under a stored session
chosen as above, this section is not run. If `x.kem` is missing on a
pre-key message that no stored session opens, it is refused.

Otherwise, in order, stopping at the first failure with no session and
nothing changed:

1. Find in the device store the device of user `U_A` whose Curve25519
   key is `sender_key`, and run steps 1 to 4 of section 6 on its device
   object (with `U_A` and its device id `D_A`). If more than one of the
   user's devices carries that Curve25519 key, refuse. If none does,
   hold the message, fetch the user's devices once, and retry; if it is
   still absent after 60 seconds, refuse. A held message spends
   nothing.
2. The pre-key message's identity key equals that device's `IK_A`.
3. `CT` is exactly 1,088 bytes.
4. The store holds a prekey secret with id `kid`. `LR` is 1 if that
   prekey was made as a last-resort prekey, else 0: the responder's
   own record decides, not the message.
5. If the store's replay record for `kid` contains
   `SHA256(EK_A ‖ CT)`, refuse (section 11).
6. The account holds the secret of the pre-key message's one-time key
   `OTK_B` (a one-time key, or the current or previous fallback key).
   `FB` is 1 if `OTK_B` is one of the device's fallback keys, else 0:
   the responder's own record decides, not the message.
7. `DH1 = X25519(OTK_B, IK_A)`, `DH2 = X25519(IK_B, EK_A)`,
   `DH3 = X25519(OTK_B, EK_A)`; none is all-zero.
8. `SS = ML-KEM-768.Decaps(seed(kid), CT)`. `PQPK_B` is recomputed from
   the seed; it is never taken from the message.
9. Derive the root key and chain key (section 7).
10. Build the receiving Olm session from them, the session keys of the
    pre-key message and its ratchet key, and decrypt the inner message.
    If its tag does not verify, fail.
11. Only now: delete the one-time key `OTK_B` if `FB` is 0;
    if `LR` is 0, erase the prekey secret `kid`; if `LR` is 1, add
    `SHA256(EK_A ‖ CT)` to the replay record for `kid`. Erase the
    secrets as in 6.12. Store the session with its record (section 13).

**Acceptance is one durable step.** Steps 4 to 11 run under a lock
that excludes every other process, thread, tab or worker sharing the
same store, and the changes of step 11 (the deleted one-time key, the
erased seed or the new replay-record entry, the stored session and its
record) are committed as one transaction to durable storage. The
decrypted plaintext is released to the caller only after that commit
succeeds. If the commit fails, the exchange is treated as refused and
the plaintext is discarded. Otherwise a crash between steps 10 and 11,
or two tabs on one store, would accept the same first message twice.

## 10. Failure

| Failure | Where | Result |
| --- | --- | --- |
| Device object names another user or device | 6.1 | refused, nothing sent |
| Device does not list the algorithm | 6.2 | refused; no classical session is made in its place |
| Any signature fails, or is by another key | 6.4 to 6.6 | refused |
| Prekey object's algorithm, user, device or id differs | 6.7 | refused |
| Encapsulation key of the wrong length or failing the modulus check | 6.8 | refused |
| An all-zero X25519 result | 6.9, 9.7 | refused |
| Pre-key message's identity key is not the device's | 9.2 | refused, nothing spent |
| `CT` of the wrong length; unknown `kid`; unknown one-time key | 9.3, 9.4, 9.6 | refused, nothing spent |
| `CT`, `kid`, or any bound value altered (`LR` and `FB` included); a wrong party on either side | 9.10 | the tag fails; refused, nothing spent |
| A repeat of an accepted first message | 9.4, 9.5, 9.6 | refused |

ML-KEM decapsulation does not report failure (FIPS 203 rejects
implicitly, returning a pseudorandom secret), so an altered `CT`
surfaces only at 9.10; an implementation MUST NOT branch on anything
that distinguishes the two cases before that step. A responder MUST NOT
answer a failed first message in a way that tells the sender which
step failed. Refusing never falls back to another algorithm. A sender
who cannot reach a device with this protocol MAY tell it so in the
clear with Matrix's `m.room_key.withheld`.

## 11. Replay, and the last-resort prekey

With a one-time Curve25519 key or a one-time ML-KEM prekey, a first
message can be accepted once: step 9.11 deletes what 9.4 or 9.6 needs.

When the home has run out of both kinds, the initiator is given the
fallback key and the last-resort prekey, and both stay with the
responder. Then:

- **Replay record.** The responder MUST keep, for each last-resort
  prekey it holds, the set of `SHA256(EK_A ‖ CT)` of the exchanges it
  has accepted under it, and refuse a repeat (9.5). The record lives
  and dies with the prekey's secret. It MUST be stored with the same
  durability as the account: a device restored from an older copy of
  its store loses the record and can be replayed to.
- **Retirement, with numbers.** These are the lead's proposals, chosen
  to be conservative and not tuned by measurement. A device replaces
  its last-resort ML-KEM prekey and its Curve25519 fallback key
  together: within one hour of next being online after either has been
  used, and otherwise every 7 days. It keeps the previous pair for 14
  days for exchanges already in flight, then erases the seed, the
  fallback secret and the replay record. It holds at most two of each.
  A replay record holds at most 10,000 entries; a prekey whose record
  is full accepts no further exchange and is replaced at once.
- **Supply.** A device keeps 50 one-time keys of each kind on its home
  and uploads more when the count the home reports for either kind
  falls below 25. Anyone may claim them, and stock clients claim the
  Curve25519 ones without ever using them here, so the supply can be
  drained by others; the client replenishes on every sync that shows a
  shortfall and exposes both counts, and what a drain costs is the
  weaker last-resort case, not a refusal.
- **After a restore.** A device that has been restored from a copy of
  its store, or cannot rule that out, MUST retire both reusable keys
  and their records at once and publish new ones, without the 14-day
  grace.
- **What is weaker meanwhile.** While a last-resort prekey lives, its
  seed can decapsulate every exchange made under it. An attacker who
  later takes the seed from the device and can also break X25519 reads
  those first keys. A one-time prekey's seed is gone after one use.
  This is the same exposure PQXDH states for its last-resort prekey.
- **The flags are bound.** `LR` and `FB` are in the derivation, each
  from the signed object on one side and the responder's own record on
  the other, so the two cannot disagree about which kind of either key
  was used: a disagreement makes the first message fail at 9.10.

## 12. No classical fallback

A device that implements this protocol:

- MUST NOT send a room key, or any other secret, in an
  `m.olm.v1.curve25519-aes-sha2` session, and MUST NOT accept one from
  such a session;
- MUST apply the same rule wherever a room key travels between
  devices: the first sharing, a re-request, and a forwarded key;
- MUST NOT upload room keys to a server-side key backup protected only
  by a classical key agreement.

A home that hides the algorithm from a device list, or withholds
prekeys, can therefore stop a message and cannot weaken it.

**What this turns off.** Each of these is a stock Matrix feature that
moves a room key or another secret by classical means, and a device of
this protocol does not do it:

- **Any classical Olm session**, in either direction, for any purpose
  (section 9).
- **Server-side key backup** as Matrix defines it
  (`m.megolm_backup.v1.curve25519-aes-sha2`). There is no backup of
  room keys until a symmetric one is specified; a user who loses every
  device loses their history.
- **History for a new device.** A person's new device gets old room
  keys only from another of their devices, over a session of this
  protocol. A lone new device has no history.
- **Secrets between a person's own devices** (cross-signing secrets,
  key requests and forwards) travel only over sessions of this
  protocol.
- **A stored offline stand-in device** (Matrix's dehydrated devices):
  not used.
- **Mixed rooms.** A stock client and a client of this protocol in one
  room cannot read each other: neither receives the other's keys.

**The room says so.** A room meant for this protocol sets its
`m.room.encryption` algorithm to a name of our own, experimental name
`x.megolm.v1.aes-sha2.olm-mlkem768`: Megolm unchanged, room keys
carried only by this protocol. A stock client then reports an
unsupported algorithm instead of failing silently message by message,
and does not send into the room. A client of this protocol sends room
keys only in rooms with that algorithm, and in a room with the stock
algorithm behaves as a client that cannot decrypt. This is the lead's
choice between the reviewer's two options (a marker, or a name); it
was not run, and the experiments used the stock room algorithm.

**Choosing among versions.** When a device lists more than one session
algorithm of this family, the initiator uses the highest that both
devices list. The list is in the signed device object, so a home
cannot remove an entry without breaking the signature.

## 13. What is stored, and when it is erased

| Thing | Stored | Erased |
| --- | --- | --- |
| One-time ML-KEM prekey: id, 64-byte seed | with the Olm account, under the same at-rest encryption; never in a backup that leaves the device | at 9.11 of the exchange that uses it |
| Last-resort ML-KEM prekey: id, seed, replay record | the same | on retirement (section 11) |
| Encapsulation randomness, `SS`, `DH1` to `DH3`, the derivation's input and output | never | before the handshake function returns, success or failure |
| The session | Olm's own pickle, plus a record: session algorithm, `kid`, `LR`, `FB`, the peer's user id, device id, `IK` and `SK`; on the initiator's side, `CT` too until a reply has been decrypted (section 8) | with the session (`CT`: once a reply has been decrypted) |

A session's record lets a client show, and an auditor check, under
which algorithm every stored session was made. A stored session with no
record is not a session of this protocol and is never used (section 9).
The record is written in the same transaction as the session (section
9).

## 14. Test vectors

Implementations are checked three ways, all of which run in this
package's `verify.sh`: the standard's ML-KEM-768 vectors against the
KEM in the build that ships; vectors for sections 6 to 9 computed from
raw secrets; and a second implementation written from this page. A
vector gives, in hex except the ids and flags, every secret input and
every derived value:

```text
# inputs
initiator_user_id = @alice1:a.example
initiator_device_id = ADEVICE1
responder_user_id = @bob1:b.example
responder_device_id = BDEVICE1
initiator_identity_secret = 06a6e6b6cf8a87c7560284d77d1b6159b27eb5323913fbd37d61781f6b01d405
initiator_ed25519_public = d5039cbb4c05c402a5e57322b2abb5c9a5144d4e96ab43fef609c51fb61297c7
responder_identity_secret = 1c2a29cadf5c6d4c4a12b16bbeb8d02473020efbcddab453bd5a9b8246e0ab54
responder_ed25519_public = 9cd56bb1a3f6f49d7619e74f15b4af9805a589338df9dd1d759f81352a10a531
base_secret = 20f4475b6f1b6cec915a4efcd4645f473f84cd6e2e0d2369b4a240f7cc6c791f
one_time_secret = 40c0bc4eb7c05d416ab6ba66e4b10e6048b89112eef8af5e784b8a6b2009143f
one_time_fallback = false
kem_seed =
  024f959868bef9c8c1c4548f91bcf044b04d08b4c0686ce5e949a00bedb044ac
  e4bc4bbd098c5853a59e3fc13f3b7bcd34f8a75dbff7b01fbea70f07dedb477b
kem_m = 0e44b125df3326b68b4f6fe1337eff324e24fd15b32aad554ee56591fdf10271
kem_key_id = AAAAAAAAAA1
kem_last_resort = true
# derived
initiator_identity_public = 636f1db668c9a78a39aa94d5015e1b22bab6b94be5d76a02c9b0829983366b48
responder_identity_public = 53f38d5fac314b7b2676385c5d9dbe3505d0ea4f8693205cec7d93274aa0d218
base_public = cedcdab14441534ea1487cb4d75556665483e6b3988c3a8208994e88fdfafb06
one_time_public = 4b75966cfcaf49fabdb86703a78bff06d8ca288ad5ce45d26cf42f0387cdfc40
kem_public_sha256 = f2a5299edeb6cc34b340a169e5e40272cda8c9f30d242a35714e0478fe2cb4aa
kem_ciphertext_sha256 = 7b7ddceed11c64495a2469ae05825d6cf9179307d2f4f1a0128a5f1ee2206f85
kem_shared_secret = 118e6a57f4069db82b1bedbf4ddc2289cb10b31ba5386a8e4ddae3ee749038f8
dh1 = 361a1016bd30d781f26d4954146176008127009f8d1fde46fda49bacaf3a325f
dh2 = 799599a433412d25d56f165c2bc9e7d87207707e2c4e1f3a7469bfe4b6eeac2d
dh3 = 2be27acf3628023f4825ae17c86766bb484ce7748587290351047a2ce0200500
context =
  0020782e6f6c6d2d6d6c6b656d3736382e763320726f6f7420616e6420636861
  696e001140616c696365313a612e6578616d706c650008414445564943453163
  6f1db668c9a78a39aa94d5015e1b22bab6b94be5d76a02c9b0829983366b48d5
  039cbb4c05c402a5e57322b2abb5c9a5144d4e96ab43fef609c51fb61297c700
  0f40626f62313a622e6578616d706c650008424445564943453153f38d5fac31
  4b7b2676385c5d9dbe3505d0ea4f8693205cec7d93274aa0d2189cd56bb1a3f6
  f49d7619e74f15b4af9805a589338df9dd1d759f81352a10a531cedcdab14441
  534ea1487cb4d75556665483e6b3988c3a8208994e88fdfafb064b75966cfcaf
  49fabdb86703a78bff06d8ca288ad5ce45d26cf42f0387cdfc4000000a782e6d
  6c6b656d373638000b414141414141414141413101f2a5299edeb6cc34b340a1
  69e5e40272cda8c9f30d242a35714e0478fe2cb4aa7b7ddceed11c64495a2469
  ae05825d6cf9179307d2f4f1a0128a5f1ee2206f85
root_key = b0f2475561de8fca091503377a73ffe61f2311221579cff21689edbbb4b2bc22
chain_key = a7173f6a0ed27eaeab8a5116123cef6095735e735bef9031c0f4aa566723f144
```

`kem_m` is the 32 bytes of encapsulation randomness (`m` of FIPS 203's
`ML-KEM.Encaps_internal`); `kem_seed` is `d ‖ z`. The `*_ed25519_public`
values in vectors are arbitrary 32-byte strings: the derivation treats
them as bytes. This is vector 1 of `vectors/handshake/rust.json`; its
inputs are those of revision 2.1's printed vector, and every value but
the context, root key and chain key is the same, since only the label
and the `FB` byte changed. The Rust and the Go implementation each made
eight positive vectors (covering all four combinations of `LR` and
`FB`), and each recomputes both sets, natively and in the WebAssembly
build.

**Negative vectors.** `vectors/handshake/negative.json` holds 22
vectors that must fail: an encapsulation key failing the modulus check
or of the wrong length (6.8), a low-order Curve25519 key on either side
(6.9, 9.7), a ciphertext of the wrong length (9.3), and an altered
ciphertext, a wrong `LR`, a wrong `FB`, another `kid`, or another name
or signing key for either party (9.10, where the two sides derive
different keys). Each names its expected outcome, and the Rust, the
WebAssembly and the Go implementation each reach it. Refusals that
depend on signatures (a prekey signed for another device, among
others) are tested in the Rust and WebAssembly builds, which hold the
signature checks; the Go implementation has only the derivation.

## 15. Where this package's code is short of this page

`packages/pqolm/` is the handshake: the checks of section 6, the
derivation, the responder's steps 9.2 to 9.11, the prekey store, the
session record, and the content of section 8. What it leaves to the
client that integrates it, and why:

- **Durability, the lock and the transaction (sections 9 and 13).** The
  crate's responder only reads the account and the prekey store. It
  returns a pending exchange holding the session, its record and the
  plaintext held back. A write (a batch of any number of pending
  exchanges, each checked against the state the earlier ones leave) gives
  the account and prekey store as they must be after step 11 of each,
  with the stored generation the write must find and the one it stores.
  The generation is a counter kept in the store's pickle and moved by
  every write. The plaintext reaches the caller's storage transaction, so
  that what the first message carries is stored with the spent keys, and
  reaches the application only through a commit step the caller calls
  after its write succeeded; this is a reading of step 11's release rule,
  recorded in section 16 ("The plaintext in the storage transaction") for
  the audit. A dropped exchange spends nothing, a stale commit hands the
  exchanges back, and a write whose outcome is unknown is recognised
  after a reload by its random id. The account and the prekey store
  pickle together (seeds, replay records inline or as separate rows bound
  by a keyed digest, publication and rotation state, the account's
  identity key). Writing those pickles, the sessions, their records and
  the derived state as one durable transaction belongs to the client's
  crypto store. So do the lock that excludes every other user of the
  stored state and a compare-and-swap on the stored generation. The
  crate's own check sees one process's memory only (README, "Accepting
  first messages").
- **Which session opens a message (section 9), and section 1's
  condition on the device store.** The crate takes the device object the
  caller's store holds; it does not look devices up, hold messages for
  60 seconds, choose among stored sessions, or decide trust.
- **Section 12** beyond the handshake: refusing classical Olm sessions in
  the client, key backup, dehydrated devices, re-requested and forwarded
  keys, and the room algorithm in rooms. The crate itself makes no
  classical session and lists no classical algorithm.
- **Section 11's timers.** Retirement after use, after 7 days, after 14
  days of grace, and after a restore, and the 50/25 supply, are
  functions of a time the caller passes in; the crate reads no clock and
  runs no timer. The limits that need no clock are enforced: at most two
  last-resort prekeys and two fallback keys, and at most 10,000
  replay-record entries per prekey. When the reusable pair is replaced
  twice within 14 days, "at most two" wins and the oldest pair is erased
  before its grace ends (README, "Rotation").
- **A bound on one-time prekeys** (implementation note, 2026-12-11).
  Section 11 says how many one-time ML-KEM prekeys to keep on the home,
  not how many a device may hold. A home that keeps reporting a low
  count, truthfully or not, would otherwise make the device hold more
  without limit. The store holds at most 5,000 (`MAX_ONE_TIME_PREKEYS`,
  100 times the supply target, as vodozemac 0.12 bounds Curve25519
  one-time keys) and, to make one more, erases the oldest first. A first
  message naming an erased prekey is refused as one naming an unknown
  prekey (step 9.4); its sender starts again with new keys. This costs
  availability only: nothing erased is ever accepted.
- **An account that lived without a prekey store** (implementation
  note, 2026-12-11). Its Curve25519 fallback key has no last-resort
  prekey beside it. When the store is made for it, that key is kept for
  the grace period as the previous pair's fallback key, beside a
  last-resort prekey made only to stand in for its partner, never
  published and erased with it. This is not the section 11 retirement
  after a restore: nothing suggests an older copy, and exchanges already
  started on the old fallback key still complete.
- **The responder's `FB` record.** It is the Olm account's own: the
  account keeps one-time keys and fallback keys apart, and the crate
  reads `FB` from that split. The prekey store keeps no second list; it
  notes the fallback key made with each last-resort prekey only to check
  that the two still pair up. If they do not (a fallback key made or
  forgotten outside the store), the store still loads, refuses to rotate,
  and asks for the section 11 retirement, which brings the two back into
  line.
- **Erasure** uses the libraries' zeroing (vodozemac's keys and shared
  secrets, ml-kem's decapsulation key, `zeroize` for the crate's own
  buffers). HKDF's internal pseudorandom key and the stack copies the
  libraries make were not inspected.
- **One recipient per content** (implementation note, 2026-12-11).
  Section 8's content carries one `x.kem`, which only the device that
  holds the named prekey can use, so a content addresses exactly one
  device: its `ciphertext` map has exactly one entry, under the
  recipient's identity key. A content with no entry or with several is
  refused as malformed, by the serde type and by `parse_content` alike,
  and so is one whose only entry is under another device's key.
- **Answering a failed first message.** The crate's errors name the step
  for local diagnosis; a client MUST NOT send them to the sender
  (section 10).

## 16. Open

The second design review found no flaw in sections 2 to 9. Of the items
it listed that would change the signed bytes or the derivation,
revision 3 takes the first; this remains, and would take a new
algorithm name:

- **A signed prekey has no freshness.** A signed creation time and a
  maximum age would close a stale-prekey case. PQXDH lacks it too.
  Deferred: it needs a clock both sides trust, and a wrong clock would
  refuse good exchanges.

And these, which change nothing on the wire:

- A symbolic model. Appendix T is an argument; until a model exists
  the protocol is "argued", not "analysed".
- **One-time keys after a restore from an older copy.** Section 11
  retires the reusable keys after a restore but keeps the one-time
  ML-KEM prekeys and Curve25519 one-time keys the copy holds. Some of
  them may have been used after the copy was taken. A first message
  under such a pair, already accepted before the restore, can then be
  accepted again by the restored device: the replay record protects only
  last-resort prekeys, and a one-time key's only protection is that it is
  gone. Also retiring every one-time ML-KEM prekey in the post-restore
  retirement would close this. The cost is up to the supply target (50)
  of exchanges in flight to those prekeys being refused, their senders
  starting again with new keys, and a full top-up of the supply. The
  package does not do this now (`retire_after_restore` keeps one-time
  prekeys). The choice is the owner's.
- **The plaintext in the storage transaction** (implementation note,
  2026-12-11; owner decision D-ACCEPT-ATOMIC, its default; for the audit
  to accept or reject). Section 9 says the decrypted plaintext "is
  released to the caller only after that commit succeeds". The first
  message carries a room key. Read strictly, the key could be stored only
  in a second transaction after the commit, and a crash between the two
  loses it for good: the one-time key and seed are spent (or the replay
  entry recorded), a repeat of the message is refused, and the stored
  session cannot open message 0 again. The package reads "the caller" as
  the application. The plaintext may be handed, before the commit, to the
  caller's storage transaction only, to derive state written in that same
  transaction (`plaintext_for_durable_write`); nothing may act on it (no
  event to the application, no key shared, no reply) until the transaction
  committed and the commit step returned. If the transaction fails,
  everything derived goes with it, so the section's guarantees (nothing
  accepted twice, nothing spent by a refused or failed exchange) hold
  unchanged. What the reading changes: after the commit, the derived
  state is already durable. The section's normative text is unchanged;
  if the audit rejects the reading, the alternatives are the strict one
  with the loss on a crash accepted, or a second transaction with the gap
  documented.
- **What else a first message carries is stored before it is acted on**
  (implementation note, 2026-12-11, S3.5's third round; under the
  D-ACCEPT-ATOMIC reading above; for the audit). The SDK series applies
  that reading to the rest of a first message too: a decrypted first
  message other than a room key (a forwarded room key, a secret, a
  verification event) is now PERSISTED, its plaintext in the account's
  stored record (`hybrid_kept`), by the same transaction that commits the
  exchange, and acted on only after that commit. It is protected as the
  store protects inbound group sessions: encrypted by the store's cipher,
  or plaintext when the store has no passphrase. It is removed once
  handled, normally by the same sync; after a crash or a refused write it
  lingers until the next sync's start, and indefinitely if the device
  never syncs again. Its own buffer is erased when dropped, but the
  copies inside the account's pickles and serialized buffers are not all
  zeroized. The alternative readings lose it on a crash between two
  transactions, with the one-time key already spent.
- **The lock of section 9 in the SDK series** (implementation note,
  2026-12-11; for the audit). Section 9 runs steps 4 to 11 under a lock
  that excludes every other user of the store. The SDK series
  (`packages/matrix-crypto`, work package S3.5) does not rest on one: its
  correctness rests on the compare-and-swap alone. Every store (memory,
  SQLite, IndexedDB) compares, inside the transaction that writes the
  account, the stored generation with the one the write was prepared
  from, and refuses the whole transaction if they differ. Two writers on
  one store may both run steps 4 to 10 on the same first message, but
  only one write commits; the other is refused, reloads, and finds the
  key spent or the replay entry recorded, so the repeat is refused.
  Nothing is accepted twice and nothing is released before its commit;
  the series tests this with two machines on one store and no lock. What
  the lock would add is liveness: without it, a writer whose write was
  refused redoes its work (once per sync, then the error is returned).
  Upstream's own cross-process lock is taken by `matrix-sdk` around sync
  processing when an application turns it on; nothing in
  `matrix-sdk-crypto` or its two bindings takes it, and the series adds
  none (a Web Locks lock for the browser binding is S3.7's). The
  normative text is unchanged: an implementation that holds the lock is
  conforming, and one that relies on the compare-and-swap alone departs
  from it in liveness, not in safety.
- **Withheld notices for a room of this protocol** (implementation note,
  2026-12-11, S3.6; for the audit). Section 12 names the room algorithm
  and section 10 allows a sender to send `m.room_key.withheld`, in the
  clear; neither says which algorithm a notice for such a room names. The
  SDK series (`packages/matrix-crypto`) names the room's own,
  `x.megolm.v1.aes-sha2.olm-mlkem768`, with Megolm v1's fields (`code`,
  `reason`, `sender_key`, and `room_id` and `session_id`, or `from_device`
  instead for `m.no_olm`). A stock client reads it as a notice for
  an unknown algorithm; a client of this protocol reads it as Megolm v1's
  notice, so its code explains the room event it cannot decrypt (as a
  stock client does for a stock room). The notice reveals no more than a
  stock one does: that this device withheld that session from that
  device, and why. (Corrected the same day, in S3.6's fix round: the first
  version recorded nothing from such a notice, which revealed the same and
  told the user nothing.)
- **Forwarded room keys and key requests** (implementation note,
  2026-12-11, S3.6; for the audit). Section 12 lets a person's new device
  get old room keys from another of their devices over a session of this
  protocol, and does not require it. The SDK series takes the narrower
  reading: it neither sends nor accepts `m.forwarded_room_key`, and neither
  sends nor answers `m.room_key_request`, for any room (an answer would
  forward a key). A forwarded key does
  not record how its session first arrived, so accepting one would let a
  key that once travelled over classical Olm, or through a backup, come
  back as if it had come over this protocol. A new device therefore has
  no history, as for a lone new device. Room keys reach a device only in
  `m.room_key` events over sessions of this protocol: one decrypted by any
  other Olm session makes no inbound session, and the inbound session
  records where its key came from (its stored algorithm is the room
  algorithm above).

- The reviewer's provisional ruling on the KEM: keep the present
  crate, add two more Rust implementations and Go's as test-only
  cross-checks on the browser build and both phones' builds, keep the
  KEM behind one interface (in this package, the `Kem` trait); the
  choice for a shipped product is the auditor's. Go's is run here; the
  other two Rust implementations are not yet.
