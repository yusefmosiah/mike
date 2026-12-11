//! The handshake's positive properties, on the native build.
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use pqolm::kem::{DefaultKem, Kem, SharedSecret, CIPHERTEXT_LEN, PUBLIC_LEN, SEED_LEN};
use pqolm::*;
use serde_json::{json, Value};
use vodozemac::olm::OlmMessage;

#[test]
fn round_trip_ratchet_and_records() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (mut o, m, id) = start(&alice, &mut bob, false, false);
    assert_eq!(o.kem_ciphertext.len(), KEM_CIPHERTEXT_LEN);
    assert_eq!(
        m.message().version(),
        4,
        "Olm message version 4: the full 32-byte tag"
    );
    let mut inbound = accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
    assert_eq!(inbound.plaintext.as_slice(), b"room key");
    assert_eq!(o.session.session_id(), inbound.session.session_id());
    assert!(
        bob.store.is_empty(),
        "the one-time ML-KEM prekey is erased on use"
    );
    // The records: same exchange, each naming the other.
    for (r, role, peer) in [
        (&o.record, Role::Initiator, &bob),
        (&inbound.record, Role::Responder, &alice),
    ] {
        assert_eq!(r.algorithm, ALGORITHM);
        assert_eq!(r.role, role);
        assert_eq!(r.kem_key_id, id);
        assert!(!r.kem_last_resort && !r.one_time_fallback);
        assert_eq!(
            (r.peer_user_id.as_str(), r.peer_device_id.as_str()),
            (peer.user.as_str(), peer.device.as_str())
        );
        assert_eq!(
            (r.peer_curve25519, r.peer_ed25519),
            (peer.acct.curve25519_key(), peer.acct.ed25519_key())
        );
        assert_eq!(r.to_json()["algorithm"], ALGORITHM);
    }
    let r = inbound.session.encrypt("ack").unwrap();
    assert_eq!(o.session.decrypt(&r).unwrap(), b"ack");
    let m3 = o.session.encrypt("after the ratchet turned").unwrap();
    assert!(matches!(m3, OlmMessage::Normal(_)));
    assert_eq!(
        inbound.session.decrypt(&m3).unwrap(),
        b"after the ratchet turned"
    );
}

#[test]
fn all_four_combinations_of_the_reusable_key_flags() {
    for (last_resort, fallback) in [(false, false), (true, false), (false, true), (true, true)] {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, last_resort, fallback);
        let otks_before = bob.acct.stored_one_time_key_count();
        let prekeys_before = bob.store.len();
        let i = accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext)
            .unwrap_or_else(|e| panic!("LR={last_resort} FB={fallback}: {e}"));
        assert_eq!(i.plaintext.as_slice(), b"room key");
        for r in [&o.record, &i.record] {
            assert_eq!(
                (r.kem_last_resort, r.one_time_fallback),
                (last_resort, fallback),
                "both records name the keys used"
            );
        }
        // 9.11: what is spent.
        let otks_after = bob.acct.stored_one_time_key_count();
        assert_eq!(
            otks_before - otks_after,
            usize::from(!fallback),
            "a one-time key is deleted, a fallback key kept"
        );
        assert_eq!(
            prekeys_before - bob.store.len(),
            usize::from(!last_resort),
            "a one-time prekey is erased, a last-resort one kept"
        );
        assert_eq!(
            bob.store.replay_record_len(&id),
            usize::from(last_resort),
            "only a last-resort prekey keeps a replay record"
        );
    }
}

#[test]
fn a_device_listing_several_versions_is_reached_under_this_one() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let object = bob
        .device_object_as("@b:y", "B", &["x.olm-mlkem768.v2", ALGORITHM, ROOM])
        .to_string();
    let dev = VerifiedDevice::from_signed_json(&object, "@b:y", "B").unwrap();
    let otk = CurveOneTimeKey::from_signed_json(&bob.otk(), &dev).unwrap();
    let (id, obj, _) = bob.kem(false);
    let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
    let mut o = create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap();
    assert_eq!(o.record.algorithm, ALGORITHM);
    let m = first(&mut o, "hi");
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
}

#[test]
fn event_content_round_trip() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (mut o, _, _) = start(&alice, &mut bob, false, false);
    let message = o.session.encrypt("second pre-key message").unwrap();
    let c = event::content(
        &alice.acct.curve25519_key(),
        &bob.acct.curve25519_key(),
        &message,
        Some((&o.record.kem_key_id, &o.kem_ciphertext)),
    )
    .unwrap();
    assert_eq!(c["algorithm"], ALGORITHM);
    assert_eq!(c[KEM_CONTENT_FIELD]["key_id"], json!(o.record.kem_key_id));
    let incoming = event::parse_content(&c.to_string(), &bob.acct.curve25519_key()).unwrap();
    let (m, kem) = incoming.require_kem().unwrap();
    assert_eq!(kem.ciphertext, o.kem_ciphertext);
    let i = accept(&alice, &mut bob, m, &kem.key_id, &kem.ciphertext).unwrap();
    assert_eq!(i.plaintext.as_slice(), b"second pre-key message");
}

#[test]
fn every_bound_value_changes_the_keys() {
    let (ka, kb, ea, eb, base, otk) = (
        [1u8; 32], [2u8; 32], [3u8; 32], [4u8; 32], [5u8; 32], [6u8; 32],
    );
    let z = [0u8; 32];
    let t = |ua: &'static str, da: &'static str, ub: &'static str, db: &'static str| Transcript {
        initiator: Party {
            user_id: ua,
            device_id: da,
            curve25519: &ka,
            ed25519: &ea,
        },
        responder: Party {
            user_id: ub,
            device_id: db,
            curve25519: &kb,
            ed25519: &eb,
        },
        base_key: &base,
        one_time_key: &otk,
        one_time_fallback: false,
        kem_key_id: "id",
        kem_last_resort: false,
        kem_public: b"ek",
        kem_ciphertext: b"ct",
    };
    let keys = |c: Transcript<'_>| {
        let k = schedule(
            &[7; 32],
            &[8; 32],
            &[9; 32],
            &[10; 32],
            &c.context().unwrap(),
        );
        (*k.root, *k.chain)
    };
    let r = t("@a:x", "A", "@b:y", "B");
    let reference = keys(r);
    let variants: Vec<(&str, Transcript<'_>)> = vec![
        (
            "boundary moved: lengths are bound",
            t("@a:xA", "", "@b:y", "B"),
        ),
        ("initiator user", t("@a2:x", "A", "@b:y", "B")),
        ("initiator device", t("@a:x", "A2", "@b:y", "B")),
        ("responder user", t("@a:x", "A", "@b2:y", "B")),
        ("responder device", t("@a:x", "A", "@b:y", "B2")),
        (
            "IK_A",
            Transcript {
                initiator: Party {
                    curve25519: &z,
                    ..r.initiator
                },
                ..r
            },
        ),
        (
            "SK_A",
            Transcript {
                initiator: Party {
                    ed25519: &z,
                    ..r.initiator
                },
                ..r
            },
        ),
        (
            "IK_B",
            Transcript {
                responder: Party {
                    curve25519: &z,
                    ..r.responder
                },
                ..r
            },
        ),
        (
            "SK_B",
            Transcript {
                responder: Party {
                    ed25519: &z,
                    ..r.responder
                },
                ..r
            },
        ),
        ("EK_A", Transcript { base_key: &z, ..r }),
        (
            "OTK_B",
            Transcript {
                one_time_key: &z,
                ..r
            },
        ),
        (
            "FB",
            Transcript {
                one_time_fallback: true,
                ..r
            },
        ),
        (
            "kid",
            Transcript {
                kem_key_id: "id2",
                ..r
            },
        ),
        (
            "LR",
            Transcript {
                kem_last_resort: true,
                ..r
            },
        ),
        (
            "PQPK_B",
            Transcript {
                kem_public: b"ek2",
                ..r
            },
        ),
        (
            "CT",
            Transcript {
                kem_ciphertext: b"ct2",
                ..r
            },
        ),
        (
            "roles swapped",
            Transcript {
                initiator: r.responder,
                responder: r.initiator,
                ..r
            },
        ),
    ];
    for (name, v) in variants {
        assert_ne!(keys(v), reference, "{name}");
    }
    // FB and LR are separate bytes in separate places: swapping which one is set changes the keys.
    assert_ne!(
        keys(Transcript {
            one_time_fallback: true,
            ..r
        }),
        keys(Transcript {
            kem_last_resort: true,
            ..r
        })
    );
    // And each secret matters, the KEM's included.
    let c = r.context().unwrap();
    let k = |a: [u8; 32], b: [u8; 32], d: [u8; 32], s: [u8; 32]| {
        let k = schedule(&a, &b, &d, &s, &c);
        (*k.root, *k.chain)
    };
    assert_eq!(k([7; 32], [8; 32], [9; 32], [10; 32]), reference);
    assert_ne!(k([0; 32], [8; 32], [9; 32], [10; 32]), reference);
    assert_ne!(k([7; 32], [0; 32], [9; 32], [10; 32]), reference);
    assert_ne!(k([7; 32], [8; 32], [0; 32], [10; 32]), reference);
    assert_ne!(k([7; 32], [8; 32], [9; 32], [0; 32]), reference);
}

#[test]
fn the_context_layout_is_the_specifications() {
    let (ka, kb, ea, eb, base, otk) = (
        [1u8; 32], [2u8; 32], [3u8; 32], [4u8; 32], [5u8; 32], [6u8; 32],
    );
    let c = Transcript {
        initiator: Party {
            user_id: "@a:x",
            device_id: "A",
            curve25519: &ka,
            ed25519: &ea,
        },
        responder: Party {
            user_id: "@b:y",
            device_id: "B",
            curve25519: &kb,
            ed25519: &eb,
        },
        base_key: &base,
        one_time_key: &otk,
        one_time_fallback: true,
        kem_key_id: "id",
        kem_last_resort: false,
        kem_public: b"ek",
        kem_ciphertext: b"ct",
    }
    .context()
    .unwrap();
    let lp = |s: &[u8]| [&(s.len() as u16).to_be_bytes()[..], s].concat();
    use sha2::{Digest, Sha256};
    let want = [
        lp(LABEL.as_bytes()),
        lp(b"@a:x"),
        lp(b"A"),
        ka.to_vec(),
        ea.to_vec(),
        lp(b"@b:y"),
        lp(b"B"),
        kb.to_vec(),
        eb.to_vec(),
        base.to_vec(),
        otk.to_vec(),
        vec![1], // FB
        lp(KEM_KEY_ALGORITHM.as_bytes()),
        lp(b"id"),
        vec![0], // LR
        Sha256::digest(b"ek").to_vec(),
        Sha256::digest(b"ct").to_vec(),
    ]
    .concat();
    assert_eq!(c, want);
    assert_eq!(LABEL.len(), 32);
}

#[test]
fn canonical_signing_bytes() {
    let v: Value = serde_json::from_str(r#"{"b":1,"a":{"d":[1,"x",{"z":null,"y":true}],"c":"é\n"},"signatures":{"u":{}},"unsigned":{}}"#).unwrap();
    assert_eq!(
        signing_bytes(&v).unwrap(),
        "{\"a\":{\"c\":\"é\\n\",\"d\":[1,\"x\",{\"y\":true,\"z\":null}]},\"b\":1}"
    );
}

// ---- the KEM is behind one interface ----------------------------------------------

static ENCAPS: AtomicUsize = AtomicUsize::new(0);
static DECAPS: AtomicUsize = AtomicUsize::new(0);

/// Another implementation of the trait: delegates to the shipped one and
/// counts calls. Proves the handshake reaches the KEM only through [`Kem`].
struct Counting;
impl Kem for Counting {
    fn public_from_seed(seed: &[u8; SEED_LEN]) -> Box<[u8; PUBLIC_LEN]> {
        DefaultKem::public_from_seed(seed)
    }
    fn check_public(public: &[u8]) -> bool {
        DefaultKem::check_public(public)
    }
    fn encapsulate(
        public: &[u8],
        m: &[u8; 32],
    ) -> Option<(Box<[u8; CIPHERTEXT_LEN]>, SharedSecret)> {
        ENCAPS.fetch_add(1, Ordering::SeqCst);
        DefaultKem::encapsulate(public, m)
    }
    fn decapsulate(seed: &[u8; SEED_LEN], ciphertext: &[u8; CIPHERTEXT_LEN]) -> SharedSecret {
        DECAPS.fetch_add(1, Ordering::SeqCst);
        DefaultKem::decapsulate(seed, ciphertext)
    }
}

#[test]
fn the_kem_can_be_swapped_without_touching_the_handshake() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let mut store = PrekeyStore::<Counting>::new(&bob.acct);
    let dev = bob.verified();
    let otk = CurveOneTimeKey::from_signed_json(&bob.otk(), &dev).unwrap();
    let (id, _) = store.generate_one_time_prekey(NOW).unwrap();
    let obj = store
        .signed_prekey(&bob.acct, &bob.user, &bob.device, &id)
        .unwrap()[format!("{KEM_KEY_ALGORITHM}:{id}")]
    .to_string();
    let kem = KemPrekey::<Counting>::from_signed_json_with(&obj, &id, &dev).unwrap();
    let mut o = create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap();
    let m = first(&mut o, "through the trait");
    let i = accept_as(
        &mut bob.acct,
        "@b:y",
        "B",
        &mut store,
        &alice.verified(),
        &m,
        &id,
        &o.kem_ciphertext,
    )
    .unwrap();
    assert_eq!(i.plaintext.as_slice(), b"through the trait");
    assert_eq!(
        (ENCAPS.load(Ordering::SeqCst), DECAPS.load(Ordering::SeqCst)),
        (1, 1)
    );
}
