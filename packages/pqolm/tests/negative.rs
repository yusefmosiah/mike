//! Every failure of the specification's section 10, and the other refusals
//! the crate is responsible for, each asserting its specific error. The
//! README maps each row of section 10 to the tests here.
mod common;

use common::*;
use pqolm::*;
use serde_json::{json, Value};
use vodozemac::{
    olm::{OlmMessage, PreKeyMessage, SessionConfig, SessionKeys},
    Curve25519PublicKey,
};

/// A Curve25519 point of order 8: X25519 with it is all-zero.
const LOW_ORDER: [u8; 32] = [
    0xe0, 0xeb, 0x7a, 0x7c, 0x3b, 0x41, 0xb8, 0xae, 0x16, 0x56, 0xe3, 0xfa, 0xf1, 0x9f, 0xc4, 0x6a,
    0xda, 0x09, 0x8d, 0xeb, 0x9c, 0x32, 0xb1, 0xfd, 0x86, 0x62, 0x05, 0x16, 0x5f, 0x49, 0xb8, 0x00,
];

fn pair() -> (Dev, Dev) {
    (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"))
}

fn edit(json: &str, f: impl FnOnce(&mut Value)) -> String {
    let mut v: Value = serde_json::from_str(json).unwrap();
    f(&mut v);
    v.to_string()
}

// ---- 6.1: the device object names another user or device ---------------------------

#[test]
fn s6_1_device_object_for_another_user_is_refused() {
    let bob = Dev::new("@b:y", "B");
    assert_eq!(
        VerifiedDevice::from_signed_json(&bob.device_keys(), "@mallory:y", "B").unwrap_err(),
        Error::WrongUser
    );
}

#[test]
fn s6_1_device_object_for_another_device_is_refused() {
    let bob = Dev::new("@b:y", "B");
    assert_eq!(
        VerifiedDevice::from_signed_json(&bob.device_keys(), "@b:y", "C").unwrap_err(),
        Error::WrongDevice
    );
}

// ---- 6.2: the device does not list the algorithm; no classical session instead ----------

#[test]
fn s6_2_device_listing_only_classical_olm_is_refused() {
    let bob = Dev::new("@b:y", "B");
    let stock = bob
        .device_object_as(
            "@b:y",
            "B",
            &["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        )
        .to_string();
    assert_eq!(
        VerifiedDevice::from_signed_json(&stock, "@b:y", "B").unwrap_err(),
        Error::AlgorithmNotOffered
    );
}

#[test]
fn s6_2_device_listing_only_the_previous_revision_is_refused() {
    let bob = Dev::new("@b:y", "B");
    let v2 = bob
        .device_object_as("@b:y", "B", &["x.olm-mlkem768.v2", ROOM])
        .to_string();
    assert_eq!(
        VerifiedDevice::from_signed_json(&v2, "@b:y", "B").unwrap_err(),
        Error::AlgorithmNotOffered
    );
}

#[test]
fn s6_2_device_with_no_or_malformed_algorithms_is_refused() {
    let bob = Dev::new("@b:y", "B");
    let none = bob.device_object_as("@b:y", "B", &[]).to_string();
    assert_eq!(
        VerifiedDevice::from_signed_json(&none, "@b:y", "B").unwrap_err(),
        Error::AlgorithmNotOffered
    );
    let mut o = bob.device_object();
    o.as_object_mut().unwrap().remove("algorithms");
    assert_eq!(
        VerifiedDevice::from_signed_json(&bob.sign(o).to_string(), "@b:y", "B").unwrap_err(),
        Error::Malformed("algorithms")
    );
    let mut o = bob.device_object();
    o["algorithms"] = json!(ALGORITHM);
    assert_eq!(
        VerifiedDevice::from_signed_json(&bob.sign(o).to_string(), "@b:y", "B").unwrap_err(),
        Error::Malformed("algorithms")
    );
}

// ---- 6.3 / 6.4: the device object's keys and signature ---------------------------------

#[test]
fn s6_4_device_object_with_a_changed_field_fails_its_signature() {
    let bob = Dev::new("@b:y", "B");
    let changed = edit(&bob.device_keys(), |v| {
        v["keys"]["curve25519:B"] = json!(Dev::new("@m:z", "M").acct.curve25519_key().to_base64())
    });
    assert_eq!(
        VerifiedDevice::from_signed_json(&changed, "@b:y", "B").unwrap_err(),
        Error::BadSignature("device keys")
    );
    let relisted = edit(&bob.device_keys(), |v| v["algorithms"] = json!([ALGORITHM]));
    assert_eq!(
        VerifiedDevice::from_signed_json(&relisted, "@b:y", "B").unwrap_err(),
        Error::BadSignature("device keys")
    );
}

#[test]
fn s6_4_device_object_without_a_signature_is_refused() {
    let bob = Dev::new("@b:y", "B");
    let unsigned = edit(&bob.device_keys(), |v| {
        v.as_object_mut().unwrap().remove("signatures");
    });
    assert_eq!(
        VerifiedDevice::from_signed_json(&unsigned, "@b:y", "B").unwrap_err(),
        Error::BadSignature("device keys")
    );
    let garbage = edit(&bob.device_keys(), |v| {
        v["signatures"]["@b:y"]["ed25519:B"] = json!("not a signature")
    });
    assert_eq!(
        VerifiedDevice::from_signed_json(&garbage, "@b:y", "B").unwrap_err(),
        Error::BadSignature("device keys")
    );
}

#[test]
fn s6_4_device_object_signed_by_a_key_other_than_the_one_it_carries_is_refused() {
    let (bob, mallory) = (Dev::new("@b:y", "B"), Dev::new("@b:y", "B"));
    // Bob's keys, signed by mallory's Ed25519 key under bob's names.
    let forged = mallory.sign(
        edit(&bob.device_keys(), |v| {
            v.as_object_mut().unwrap().remove("signatures");
        })
        .parse::<Value>()
        .unwrap(),
    );
    assert_eq!(
        VerifiedDevice::from_signed_json(&forged.to_string(), "@b:y", "B").unwrap_err(),
        Error::BadSignature("device keys")
    );
    // A signature filed under another user id is not found.
    let other_slot = edit(&bob.device_keys(), |v| {
        let sig = v["signatures"]["@b:y"].clone();
        v["signatures"] = json!({ "@other:y": sig });
    });
    assert_eq!(
        VerifiedDevice::from_signed_json(&other_slot, "@b:y", "B").unwrap_err(),
        Error::BadSignature("device keys")
    );
}

#[test]
fn s6_3_device_object_missing_or_undecodable_keys_is_refused() {
    let bob = Dev::new("@b:y", "B");
    let mut o = bob.device_object();
    o["keys"]["ed25519:B"] = json!("!!");
    assert_eq!(
        VerifiedDevice::from_signed_json(&bob.sign(o).to_string(), "@b:y", "B").unwrap_err(),
        Error::Malformed("ed25519 key")
    );
    let mut o = bob.device_object();
    o["keys"].as_object_mut().unwrap().remove("curve25519:B");
    assert_eq!(
        VerifiedDevice::from_signed_json(&bob.sign(o).to_string(), "@b:y", "B").unwrap_err(),
        Error::Malformed("a required string member is missing")
    );
    assert_eq!(
        VerifiedDevice::from_signed_json("[]", "@b:y", "B").unwrap_err(),
        Error::Malformed("device keys")
    );
    assert_eq!(
        VerifiedDevice::from_signed_json("{", "@b:y", "B").unwrap_err(),
        Error::Malformed("device keys")
    );
}

// ---- 6.5: the Curve25519 object -----------------------------------------------------

#[test]
fn s6_5_curve25519_key_signed_by_another_device_is_refused() {
    let (bob, mut mallory) = (Dev::new("@b:y", "B"), Dev::new("@b:y", "B"));
    assert_eq!(
        CurveOneTimeKey::from_signed_json(&mallory.otk(), &bob.verified()).unwrap_err(),
        Error::BadSignature("one-time key")
    );
}

#[test]
fn s6_5_curve25519_key_altered_after_signing_is_refused() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    let swapped = edit(&bob.otk(), |v| {
        v["key"] = json!(Dev::new("@m:z", "M").acct.curve25519_key().to_base64())
    });
    assert_eq!(
        CurveOneTimeKey::from_signed_json(&swapped, &dev).unwrap_err(),
        Error::BadSignature("one-time key")
    );
    let unsigned = edit(&bob.otk(), |v| {
        v.as_object_mut().unwrap().remove("signatures");
    });
    assert_eq!(
        CurveOneTimeKey::from_signed_json(&unsigned, &dev).unwrap_err(),
        Error::BadSignature("one-time key")
    );
}

#[test]
fn s6_5_a_home_cannot_hide_or_add_the_fallback_mark() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    let fb = bob.fallback();
    assert!(CurveOneTimeKey::from_signed_json(&fb, &dev)
        .unwrap()
        .is_fallback());
    let stripped = edit(&fb, |v| {
        v.as_object_mut().unwrap().remove("fallback");
    });
    assert_eq!(
        CurveOneTimeKey::from_signed_json(&stripped, &dev).unwrap_err(),
        Error::BadSignature("one-time key")
    );
    let added = edit(&bob.otk(), |v| v["fallback"] = json!(true));
    assert_eq!(
        CurveOneTimeKey::from_signed_json(&added, &dev).unwrap_err(),
        Error::BadSignature("one-time key")
    );
}

#[test]
fn s6_5_curve25519_fallback_mark_must_be_a_boolean() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    let k = bob.acct.generate_one_time_keys(1).created[0];
    for bad in [json!("true"), json!(1), json!(null)] {
        let o = bob.sign(json!({ "key": k.to_base64(), "fallback": bad }));
        assert_eq!(
            CurveOneTimeKey::from_signed_json(&o.to_string(), &dev).unwrap_err(),
            Error::Malformed("fallback"),
            "{bad}"
        );
    }
}

// ---- 6.6: the ML-KEM prekey's signature ------------------------------------------------

#[test]
fn s6_6_kem_prekey_signed_by_another_key_is_refused() {
    let (bob, mut mallory) = (Dev::new("@b:y", "B"), Dev::new("@b:y", "B"));
    let (id, obj, _) = mallory.kem(false);
    assert_eq!(
        KemPrekey::from_signed_json(&obj, &id, &bob.verified()).unwrap_err(),
        Error::BadSignature("kem prekey")
    );
}

#[test]
fn s6_6_kem_prekey_altered_after_signing_is_refused() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    let (id, obj, _) = bob.kem(true);
    let byte = edit(&obj, |v| {
        let k = v["key"].as_str().unwrap().to_owned();
        v["key"] = json!(format!(
            "{}{}",
            if k.starts_with('A') { "B" } else { "A" },
            &k[1..]
        ));
    });
    assert_eq!(
        KemPrekey::from_signed_json(&byte, &id, &dev).unwrap_err(),
        Error::BadSignature("kem prekey")
    );
    let downgraded = edit(&obj, |v| {
        v.as_object_mut().unwrap().remove("fallback");
    });
    assert_eq!(
        KemPrekey::from_signed_json(&downgraded, &id, &dev).unwrap_err(),
        Error::BadSignature("kem prekey")
    );
}

// ---- 6.7: the prekey object says what it is -----------------------------------------

#[test]
fn s6_7_prekey_algorithm_user_device_or_id_differing_is_refused() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    let (id, public) = bob.store.generate_one_time_prekey(NOW).unwrap();
    let good = bob.kem_object(&id, &public, false);
    assert!(KemPrekey::from_signed_json(&bob.sign(good.clone()).to_string(), &id, &dev).is_ok());
    assert_eq!(
        KemPrekey::from_signed_json(&bob.sign(good.clone()).to_string(), "other", &dev)
            .unwrap_err(),
        Error::PrekeyFieldMismatch("key_id")
    );
    for (field, value, want) in [
        (
            "algorithm",
            json!("signed_curve25519"),
            Error::PrekeyFieldMismatch("algorithm"),
        ),
        (
            "algorithm",
            json!("x.mlkem1024"),
            Error::PrekeyFieldMismatch("algorithm"),
        ),
        (
            "user_id",
            json!("@c:y"),
            Error::PrekeyFieldMismatch("user_id"),
        ),
        (
            "device_id",
            json!("C"),
            Error::PrekeyFieldMismatch("device_id"),
        ),
        (
            "key_id",
            json!("other"),
            Error::PrekeyFieldMismatch("key_id"),
        ),
        ("fallback", json!("yes"), Error::Malformed("fallback")),
        ("fallback", json!(1), Error::Malformed("fallback")),
    ] {
        let mut o = good.clone();
        o[field] = value;
        assert_eq!(
            KemPrekey::from_signed_json(&bob.sign(o).to_string(), &id, &dev).unwrap_err(),
            want,
            "{field}"
        );
    }
}

#[test]
fn s6_7_a_signed_curve25519_key_offered_as_the_kem_prekey_is_refused() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    // Its signed bytes have no `algorithm`: it does not name the KEM.
    assert_eq!(
        KemPrekey::from_signed_json(&bob.otk(), "AAAA", &dev).unwrap_err(),
        Error::Malformed("a required string member is missing")
    );
}

#[test]
fn s6_7_a_prekey_signed_for_another_device_is_refused() {
    // The same keys serve two device ids; a prekey signed naming one fails for the other.
    let mut bob = Dev::new("@b:y", "B");
    let twin = bob.alias("@b:y", "B2");
    let (id, obj, _) = bob.kem(false);
    let twin_dev = twin.verified();
    // Re-file the signature under the twin's device id: the signed bytes still name device B.
    let refiled = edit(&obj, |v| {
        let sig = v["signatures"]["@b:y"]["ed25519:B"].clone();
        v["signatures"] = json!({ "@b:y": { "ed25519:B2": sig } });
    });
    assert_eq!(
        KemPrekey::from_signed_json(&refiled, &id, &twin_dev).unwrap_err(),
        Error::PrekeyFieldMismatch("device_id")
    );
    // And for another user.
    let other_user = bob.alias("@c:y", "B");
    let refiled = edit(&obj, |v| {
        let sig = v["signatures"]["@b:y"].clone();
        v["signatures"] = json!({ "@c:y": sig });
    });
    assert_eq!(
        KemPrekey::from_signed_json(&refiled, &id, &other_user.verified()).unwrap_err(),
        Error::PrekeyFieldMismatch("user_id")
    );
}

// ---- 6.8: the encapsulation key ---------------------------------------------------

#[test]
fn s6_8_encapsulation_key_of_the_wrong_length_is_refused() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    let (id, public) = bob.store.generate_one_time_prekey(NOW).unwrap();
    for len in [
        0,
        1,
        KEM_PUBLIC_LEN - 1,
        KEM_PUBLIC_LEN + 1,
        2 * KEM_PUBLIC_LEN,
    ] {
        let mut k = public.clone();
        k.resize(len, 0);
        assert_eq!(
            KemPrekey::from_signed_json(
                &bob.sign(bob.kem_object(&id, &k, false)).to_string(),
                &id,
                &dev
            )
            .unwrap_err(),
            Error::InvalidKemKey,
            "{len}"
        );
    }
    let mut o = bob.kem_object(&id, &public, false);
    o["key"] = json!("not base64!");
    assert_eq!(
        KemPrekey::from_signed_json(&bob.sign(o).to_string(), &id, &dev).unwrap_err(),
        Error::Malformed("kem key")
    );
}

#[test]
fn s6_8_encapsulation_key_failing_the_modulus_check_is_refused() {
    let mut bob = Dev::new("@b:y", "B");
    let dev = bob.verified();
    let (id, public) = bob.store.generate_one_time_prekey(NOW).unwrap();
    // First coefficient 0xFFF >= q = 3329; and a last coefficient likewise.
    let mut first = public.clone();
    first[0] = 0xFF;
    first[1] |= 0x0F;
    let mut last = public.clone();
    let end = 1152; // the polynomial vector ends here; the last 32 bytes are rho
    last[end - 1] = 0xFF;
    last[end - 2] |= 0xF0;
    for (name, k) in [("first", first), ("last", last)] {
        assert_eq!(
            KemPrekey::from_signed_json(
                &bob.sign(bob.kem_object(&id, &k, false)).to_string(),
                &id,
                &dev
            )
            .unwrap_err(),
            Error::InvalidKemKey,
            "{name}"
        );
    }
}

// ---- 6.9 and 9.7: an all-zero X25519 result -------------------------------------------

#[test]
fn s6_9_a_low_order_one_time_key_is_refused_before_anything_is_sent() {
    let (alice, mut bob) = pair();
    let dev = bob.verified();
    for point in [LOW_ORDER, [0u8; 32]] {
        let o = bob.sign(json!({ "key": vodozemac::base64_encode(point) }));
        let otk = CurveOneTimeKey::from_signed_json(&o.to_string(), &dev).unwrap();
        let (id, obj, _) = bob.kem(false);
        let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
        assert_eq!(
            create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap_err(),
            Error::NonContributory
        );
    }
}

#[test]
fn s6_9_a_low_order_identity_key_is_refused_before_anything_is_sent() {
    let (alice, mut bob) = pair();
    let mut o = bob.device_object();
    o["keys"]["curve25519:B"] = json!(vodozemac::base64_encode(LOW_ORDER));
    let dev = VerifiedDevice::from_signed_json(&bob.sign(o).to_string(), "@b:y", "B").unwrap();
    let otk = CurveOneTimeKey::from_signed_json(&bob.otk(), &dev).unwrap();
    let (id, obj, _) = bob.kem(false);
    let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
    assert_eq!(
        create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap_err(),
        Error::NonContributory
    );
}

#[test]
fn s9_7_a_low_order_base_key_is_refused_and_nothing_is_spent() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    let before = spendable(&bob, &id);
    let keys = SessionKeys {
        identity_key: m.identity_key(),
        base_key: Curve25519PublicKey::from_bytes(LOW_ORDER),
        one_time_key: m.one_time_key(),
    };
    let forged = PreKeyMessage::wrap(keys, m.message().clone());
    assert_eq!(
        accept(&alice, &mut bob, &forged, &id, &o.kem_ciphertext).unwrap_err(),
        Error::NonContributory
    );
    assert_eq!(spendable(&bob, &id), before);
    assert!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok(),
        "the true message still opens"
    );
}

#[test]
fn s9_7_a_low_order_initiator_identity_key_is_refused_and_nothing_is_spent() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    let before = spendable(&bob, &id);
    // A device object (signed by its own key) whose identity key is a low-order point, and a message naming it.
    let mut obj = alice.device_object();
    obj["keys"]["curve25519:A"] = json!(vodozemac::base64_encode(LOW_ORDER));
    let weak = VerifiedDevice::from_signed_json(&alice.sign(obj).to_string(), "@a:x", "A").unwrap();
    let keys = SessionKeys {
        identity_key: Curve25519PublicKey::from_bytes(LOW_ORDER),
        base_key: m.base_key(),
        one_time_key: m.one_time_key(),
    };
    let forged = PreKeyMessage::wrap(keys, m.message().clone());
    let err = accept_as(
        &mut bob.acct,
        "@b:y",
        "B",
        &mut bob.store,
        &weak,
        &forged,
        &id,
        &o.kem_ciphertext,
    )
    .unwrap_err();
    assert_eq!(err, Error::NonContributory);
    assert_eq!(spendable(&bob, &id), before);
}

// ---- 9.2: the pre-key message's identity key ----------------------------------------

#[test]
fn s9_2_identity_key_not_the_devices_is_refused_and_nothing_is_spent() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    let before = spendable(&bob, &id);
    let eve = Dev::new("@a:x", "A"); // same names, other keys
    assert_eq!(
        accept(&eve, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::IdentityMismatch
    );
    assert_eq!(spendable(&bob, &id), before);
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
}

// ---- 9.3, 9.4, 9.6: ciphertext length, unknown prekey, unknown one-time key -----------

#[test]
fn s9_3_ciphertext_of_the_wrong_length_is_refused_and_nothing_is_spent() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, true, true);
    let before = spendable(&bob, &id);
    for len in [0, 1, KEM_CIPHERTEXT_LEN - 1, KEM_CIPHERTEXT_LEN + 1] {
        let mut ct = o.kem_ciphertext.clone();
        ct.resize(len, 0);
        assert_eq!(
            accept(&alice, &mut bob, &m, &id, &ct).unwrap_err(),
            Error::BadKemCiphertextLength,
            "{len}"
        );
    }
    assert_eq!(spendable(&bob, &id), before);
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
}

#[test]
fn s9_4_unknown_prekey_id_is_refused_and_nothing_is_spent() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    let before = spendable(&bob, &id);
    for kid in ["nope", "", &format!("{id}x")] {
        assert_eq!(
            accept(&alice, &mut bob, &m, kid, &o.kem_ciphertext).unwrap_err(),
            Error::UnknownKemPrekey,
            "{kid}"
        );
    }
    assert_eq!(spendable(&bob, &id), before);
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
}

#[test]
fn s9_6_unknown_one_time_key_is_refused_and_nothing_is_spent() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    bob.acct.remove_one_time_key(m.one_time_key()).unwrap();
    let before = spendable(&bob, &id);
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownOneTimeKey
    );
    assert_eq!(
        spendable(&bob, &id),
        before,
        "the ML-KEM prekey was not spent"
    );
}

#[test]
fn s9_6_a_forgotten_fallback_key_is_unknown() {
    let (alice, mut bob) = pair();
    // A one-time prekey with the fallback key, so that 9.4 passes and 9.6 decides.
    let (o, m, id) = start(&alice, &mut bob, false, true);
    // The used key becomes the previous one, and its grace ends.
    bob.store.rotate_reusable_keys(&mut bob.acct, NOW).unwrap();
    assert!(bob
        .store
        .erase_expired_reusable_keys(&mut bob.acct, NOW + REUSABLE_GRACE_SECS)
        .unwrap()
        .is_some());
    assert!(!is_fallback_key(&bob.acct, &m.one_time_key()).unwrap());
    let before = spendable(&bob, &id);
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownOneTimeKey
    );
    assert_eq!(
        spendable(&bob, &id),
        before,
        "the one-time ML-KEM prekey was not spent"
    );
}

// ---- 9.10: anything altered, or a wrong party: the tag fails ------------------------------

/// Runs `f` against a fresh exchange and checks it fails at the tag with
/// nothing spent, then that the true message still opens.
/// The closure snapshots the responder with [`Snap::take`] right before its
/// refused call (some cases mint extra keys first).
struct Snap(Option<Spendable>, String);
impl Snap {
    fn take(&mut self, bob: &Dev) {
        self.0 = Some(spendable(bob, &self.1));
    }
}

fn tag_fails(
    last_resort: bool,
    fallback: bool,
    f: impl FnOnce(&Dev, &mut Dev, &Outbound, &PreKeyMessage, &str, &mut Snap) -> Result<Inbound, Error>,
) {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, last_resort, fallback);
    let mut snap = Snap(None, id.clone());
    assert_eq!(
        f(&alice, &mut bob, &o, &m, &id, &mut snap).unwrap_err(),
        Error::FirstMessage
    );
    let before = snap.0.expect("the case took its snapshot");
    assert_eq!(spendable(&bob, &id), before, "nothing spent");
    assert!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok(),
        "the true message still opens"
    );
}

#[test]
fn s9_10_altered_ciphertext_fails_the_tag() {
    for i in [0, 7, KEM_CIPHERTEXT_LEN - 1] {
        tag_fails(false, false, |a, b, o, m, id, snap| {
            let mut ct = o.kem_ciphertext.clone();
            ct[i] ^= 1;
            snap.take(b);
            accept(a, b, m, id, &ct)
        });
    }
}

#[test]
fn s9_10_a_ciphertext_altered_and_a_bound_value_altered_fail_alike() {
    // ML-KEM rejects implicitly: an altered CT must look exactly like any other mismatch.
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    let mut ct = o.kem_ciphertext.clone();
    ct[100] ^= 0x40;
    let altered_ct = accept(&alice, &mut bob, &m, &id, &ct).unwrap_err();
    let wrong_name = accept_as(
        &mut bob.acct,
        "@b:y",
        "B9",
        &mut bob.store,
        &alice.verified(),
        &m,
        &id,
        &o.kem_ciphertext,
    )
    .unwrap_err();
    assert_eq!(altered_ct, wrong_name);
    assert_eq!(altered_ct, Error::FirstMessage);
}

#[test]
fn s9_10_the_ciphertext_of_another_exchange_fails_the_tag() {
    tag_fails(true, true, |a, b, _o, m, id, snap| {
        // A second initiator's valid ciphertext under the same prekey.
        let carol = Dev::new("@c:z", "C");
        let dev = b.verified();
        let otk = CurveOneTimeKey::from_signed_json(&b.otk(), &dev).unwrap();
        let obj = b
            .store
            .signed_prekey(&b.acct, &b.user, &b.device, id)
            .unwrap()[format!("{KEM_KEY_ALGORITHM}:{id}")]
        .to_string();
        let kem = KemPrekey::from_signed_json(&obj, id, &dev).unwrap();
        let other =
            create_outbound(&carol.acct, &carol.user, &carol.device, &dev, &otk, &kem).unwrap();
        snap.take(b);
        accept(a, b, m, id, &other.kem_ciphertext)
    });
}

#[test]
fn s9_10_another_held_prekey_id_fails_the_tag() {
    tag_fails(false, false, |a, b, o, m, _id, snap| {
        let (other, _, _) = b.kem(false);
        snap.take(b);
        let r = accept(a, b, m, &other, &o.kem_ciphertext);
        assert_eq!(b.store.len(), 2, "neither prekey spent");
        r
    });
}

#[test]
fn s9_10_initiator_under_another_user_or_device_fails_the_tag() {
    for (u, d) in [("@a:x", "A2"), ("@other:x", "A")] {
        tag_fails(false, false, |a, b, o, m, id, snap| {
            // The same keys, validly self-signed under another name.
            let alias = a.alias(u, d).verified();
            snap.take(b);
            accept_as(
                &mut b.acct,
                "@b:y",
                "B",
                &mut b.store,
                &alias,
                m,
                id,
                &o.kem_ciphertext,
            )
        });
    }
}

#[test]
fn s9_10_initiator_with_another_signing_key_fails_the_tag() {
    tag_fails(false, false, |a, b, o, m, id, snap| {
        // A device object with alice's Curve25519 key but another Ed25519 key, self-signed by that key.
        let other = Dev::new("@a:x", "A");
        let mut obj = other.device_object();
        obj["keys"]["curve25519:A"] = json!(a.acct.curve25519_key().to_base64());
        let dev =
            VerifiedDevice::from_signed_json(&other.sign(obj).to_string(), "@a:x", "A").unwrap();
        snap.take(b);
        accept_as(
            &mut b.acct,
            "@b:y",
            "B",
            &mut b.store,
            &dev,
            m,
            id,
            &o.kem_ciphertext,
        )
    });
}

#[test]
fn s9_10_responder_under_another_name_fails_the_tag() {
    for (u, d) in [("@b:y", "B2"), ("@b2:y", "B")] {
        tag_fails(false, false, |a, b, o, m, id, snap| {
            snap.take(b);
            accept_as(
                &mut b.acct,
                u,
                d,
                &mut b.store,
                &a.verified(),
                m,
                id,
                &o.kem_ciphertext,
            )
        });
    }
}

#[test]
fn s9_10_last_resort_flag_disagreement_fails_the_tag() {
    // The initiator was shown the last-resort prekey without its flag (re-signed by the device itself,
    // so only the derivation can tell): the responder's own record says LR = 1.
    tag_fails(true, false, |a, b, _o, _m, id, snap| {
        let dev = b.verified();
        let signed = b
            .store
            .signed_prekey(&b.acct, &b.user, &b.device, id)
            .unwrap()[format!("{KEM_KEY_ALGORITHM}:{id}")]
        .clone();
        let stripped = b.sign(
            edit(&signed.to_string(), |v| {
                v.as_object_mut().unwrap().remove("fallback");
            })
            .parse()
            .unwrap(),
        );
        let kem = KemPrekey::from_signed_json(&stripped.to_string(), id, &dev).unwrap();
        assert!(!kem.is_last_resort());
        let otk = CurveOneTimeKey::from_signed_json(&b.otk(), &dev).unwrap();
        let mut o3 = create_outbound(&a.acct, &a.user, &a.device, &dev, &otk, &kem).unwrap();
        let m3 = first(&mut o3, "x");
        snap.take(b);
        accept(a, b, &m3, id, &o3.kem_ciphertext)
    });
}

#[test]
fn s9_10_last_resort_flag_claimed_for_a_one_time_prekey_fails_the_tag() {
    tag_fails(false, false, |a, b, _o, _m, _id, snap| {
        let dev = b.verified();
        let (kid, public) = b.store.generate_one_time_prekey(NOW).unwrap();
        let lied = b.sign(b.kem_object(&kid, &public, true));
        let kem = KemPrekey::from_signed_json(&lied.to_string(), &kid, &dev).unwrap();
        let otk = CurveOneTimeKey::from_signed_json(&b.otk(), &dev).unwrap();
        let mut o3 = create_outbound(&a.acct, &a.user, &a.device, &dev, &otk, &kem).unwrap();
        let m3 = first(&mut o3, "x");
        snap.take(b);
        let r = accept(a, b, &m3, &kid, &o3.kem_ciphertext);
        assert_eq!(b.store.len(), 2, "the one-time prekey was not spent");
        r
    });
}

#[test]
fn s9_10_fallback_flag_hidden_from_the_initiator_fails_the_tag() {
    // New in revision 3: FB is bound. The device's fallback key, signed without its mark.
    tag_fails(false, true, |a, b, _o, _m, id, snap| {
        let dev = b.verified();
        let k = b.fallback_current();
        let unmarked = b.sign(json!({ "key": k.to_base64() }));
        let otk = CurveOneTimeKey::from_signed_json(&unmarked.to_string(), &dev).unwrap();
        assert!(!otk.is_fallback());
        let (kid, obj, _) = b.kem(false);
        let kem = KemPrekey::from_signed_json(&obj, &kid, &dev).unwrap();
        let mut o3 = create_outbound(&a.acct, &a.user, &a.device, &dev, &otk, &kem).unwrap();
        let m3 = first(&mut o3, "x");
        let held = b.store.len();
        snap.take(b);
        let r = accept(a, b, &m3, &kid, &o3.kem_ciphertext);
        assert!(
            b.store.replay_record_len(id) == 0 && b.store.len() == held,
            "nothing spent"
        );
        r
    });
}

#[test]
fn s9_10_fallback_flag_claimed_for_a_one_time_key_fails_the_tag() {
    tag_fails(false, false, |a, b, _o, _m, _id, snap| {
        let dev = b.verified();
        let k = b.acct.generate_one_time_keys(1).created[0];
        b.acct.mark_keys_as_published();
        let marked = b.sign(json!({ "key": k.to_base64(), "fallback": true }));
        let otk = CurveOneTimeKey::from_signed_json(&marked.to_string(), &dev).unwrap();
        assert!(otk.is_fallback());
        let (kid, obj, _) = b.kem(false);
        let kem = KemPrekey::from_signed_json(&obj, &kid, &dev).unwrap();
        let mut o3 = create_outbound(&a.acct, &a.user, &a.device, &dev, &otk, &kem).unwrap();
        let m3 = first(&mut o3, "x");
        let before = b.acct.stored_one_time_key_count();
        snap.take(b);
        let r = accept(a, b, &m3, &kid, &o3.kem_ciphertext);
        assert_eq!(
            b.acct.stored_one_time_key_count(),
            before,
            "the one-time key was not spent"
        );
        r
    });
}

#[test]
fn s9_6_fb_is_read_from_the_account_even_for_a_fallback_key_made_behind_the_stores_back() {
    // FB comes from the account's own split between one-time and fallback
    // keys, so a fallback key made on the account directly is still known as
    // one and the exchange succeeds with FB = 1. The store notices the
    // account moved without it: rotation refuses until the keys are retired.
    let (alice, mut bob) = pair();
    bob.acct.generate_fallback_key();
    let k = *bob.acct.fallback_key().values().next().unwrap();
    bob.acct.mark_keys_as_published();
    let dev = bob.verified();
    let otk = CurveOneTimeKey::from_signed_json(
        &bob.sign(json!({ "key": k.to_base64(), "fallback": true }))
            .to_string(),
        &dev,
    )
    .unwrap();
    let (id, obj, _) = bob.kem(false);
    let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
    let mut o = create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap();
    let m = first(&mut o, "x");
    let i = accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
    assert!(i.record.one_time_fallback, "FB = 1 on both sides");
    assert!(
        bob.acct.find_one_time_key(&k).is_some(),
        "a fallback key is kept"
    );
    assert_eq!(
        bob.store.check_consistency(&bob.acct).unwrap_err(),
        Error::Inconsistent("fallback keys")
    );
    let before = state(&bob);
    assert_eq!(
        bob.store
            .rotate_reusable_keys(&mut bob.acct, NOW)
            .unwrap_err(),
        Error::NeedsRetirement
    );
    assert_eq!(state(&bob), before, "the refusal changed nothing");
    assert!(bob.store.needs_retirement());
    assert_eq!(
        bob.store.rotation_due(NOW),
        Some(RotationReason::NeedsRetirement)
    );
    bob.store.retire_after_restore(&mut bob.acct, NOW).unwrap();
    bob.store.check_consistency(&bob.acct).unwrap();
    assert!(!bob.store.needs_retirement());
    assert!(
        !is_fallback_key(&bob.acct, &k).unwrap(),
        "the stray key is gone"
    );
}

#[test]
fn s9_10_altered_inner_message_fails_the_tag() {
    tag_fails(false, false, |a, b, o, m, id, snap| {
        let mut bytes = m.message().to_bytes();
        let n = bytes.len();
        bytes[n - 40] ^= 1; // inside the ciphertext, before the 32-byte tag
        let inner = vodozemac::olm::Message::from_bytes(&bytes).unwrap();
        let forged = PreKeyMessage::wrap(m.session_keys(), inner);
        snap.take(b);
        accept(a, b, &forged, id, &o.kem_ciphertext)
    });
}

// ---- 9.4 / 9.5 / 9.6: a repeat of an accepted first message ------------------------------

#[test]
fn replay_with_one_time_keys_of_both_kinds_is_refused_at_9_4() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownKemPrekey
    );
}

#[test]
fn replay_with_a_one_time_prekey_and_the_fallback_key_is_refused_at_9_4() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, false, true);
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownKemPrekey
    );
}

#[test]
fn replay_with_the_last_resort_prekey_and_a_one_time_key_is_refused_at_9_5_and_9_6() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, true, false);
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
    // The replay record holds it, and 9.5 comes first.
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::Replay
    );
    // The second line: the one-time key 9.6 needs is gone, so a store that had
    // lost the record (but kept the seed) would still refuse at 9.6.
    assert!(bob.acct.find_one_time_key(&m.one_time_key()).is_none());
    assert_eq!(bob.store.len(), 1, "the last-resort seed is kept");
}

#[test]
fn replay_with_both_reusable_keys_is_refused_at_9_5_by_the_record() {
    let (alice, mut bob) = pair();
    let (o, m, id) = start(&alice, &mut bob, true, true);
    assert!(accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).is_ok());
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::Replay
    );
    assert_eq!(bob.store.len(), 1, "the last-resort prekey is kept");
    // A second, different exchange under the same two reusable keys is accepted, once.
    let carol = Dev::new("@c:z", "C");
    let dev = bob.verified();
    let otk = CurveOneTimeKey::from_signed_json(
        &bob.sign(json!({ "key": bob.fallback_current().to_base64(), "fallback": true }))
            .to_string(),
        &dev,
    )
    .unwrap();
    let obj = bob
        .store
        .signed_prekey(&bob.acct, &bob.user, &bob.device, &id)
        .unwrap()[format!("{KEM_KEY_ALGORITHM}:{id}")]
    .to_string();
    let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
    let mut o2 =
        create_outbound(&carol.acct, &carol.user, &carol.device, &dev, &otk, &kem).unwrap();
    let m2 = first(&mut o2, "another room key");
    assert_eq!(
        accept(&carol, &mut bob, &m2, &id, &o2.kem_ciphertext)
            .unwrap()
            .plaintext
            .as_slice(),
        b"another room key"
    );
    assert_eq!(
        accept(&carol, &mut bob, &m2, &id, &o2.kem_ciphertext).unwrap_err(),
        Error::Replay
    );
    assert_eq!(bob.store.replay_record_len(&id), 2);
    // Retiring the prekey erases the seed and its record.
    bob.store.retire_after_restore(&mut bob.acct, NOW).unwrap();
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownKemPrekey
    );
}

// ---- section 9: the event content ---------------------------------------------------

#[test]
fn s9_content_under_another_algorithm_is_not_processed() {
    let bob = Dev::new("@b:y", "B");
    for alg in [
        json!("m.olm.v1.curve25519-aes-sha2"),
        json!("x.olm-mlkem768.v2"),
        json!(null),
    ] {
        let c = json!({ "algorithm": alg, "sender_key": bob.acct.curve25519_key().to_base64(), "ciphertext": {} });
        assert_eq!(
            event::parse_content(&c.to_string(), &bob.acct.curve25519_key()).unwrap_err(),
            Error::WrongAlgorithm,
            "{alg}"
        );
    }
}

#[test]
fn s9_a_pre_key_message_without_x_kem_is_refused() {
    let (alice, mut bob) = pair();
    let (mut o, _, _) = start(&alice, &mut bob, false, false);
    let message = o.session.encrypt("x").unwrap();
    assert_eq!(
        event::content(
            &alice.acct.curve25519_key(),
            &bob.acct.curve25519_key(),
            &message,
            None
        )
        .unwrap_err(),
        Error::MissingKem
    );
    let with = event::content(
        &alice.acct.curve25519_key(),
        &bob.acct.curve25519_key(),
        &message,
        Some((&o.record.kem_key_id, &o.kem_ciphertext)),
    )
    .unwrap();
    let without = edit(&with.to_string(), |v| {
        v.as_object_mut().unwrap().remove(KEM_CONTENT_FIELD);
    });
    let incoming = event::parse_content(&without, &bob.acct.curve25519_key()).unwrap();
    assert_eq!(incoming.require_kem().unwrap_err(), Error::MissingKem);
}

#[test]
fn s8_a_normal_message_carrying_x_kem_is_refused() {
    let (alice, mut bob) = pair();
    let (mut o, m, id) = start(&alice, &mut bob, false, false);
    let mut i = accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
    o.session
        .decrypt(&i.session.encrypt("ack").unwrap())
        .unwrap();
    let normal = o.session.encrypt("normal").unwrap();
    assert!(matches!(normal, OlmMessage::Normal(_)));
    assert_eq!(
        event::content(
            &alice.acct.curve25519_key(),
            &bob.acct.curve25519_key(),
            &normal,
            Some((&id, &o.kem_ciphertext))
        )
        .unwrap_err(),
        Error::Malformed("x.kem on a normal message")
    );
    let c = event::content(
        &alice.acct.curve25519_key(),
        &bob.acct.curve25519_key(),
        &normal,
        None,
    )
    .unwrap();
    let smuggled = edit(
        &c.to_string(),
        |v| {
            v[KEM_CONTENT_FIELD] =
                json!({ "key_id": id, "ciphertext": vodozemac::base64_encode(&o.kem_ciphertext) })
        },
    );
    assert_eq!(
        event::parse_content(&smuggled, &bob.acct.curve25519_key()).unwrap_err(),
        Error::Malformed("x.kem on a normal message")
    );
}

// ---- section 12: no classical session, in either direction --------------------------------

#[test]
fn s12_stock_olm_cannot_open_a_hybrid_first_message() {
    let (alice, mut bob) = pair();
    let (_o, m, _) = start(&alice, &mut bob, false, false);
    for cfg in [SessionConfig::version_1(), SessionConfig::version_2()] {
        assert!(bob
            .acct
            .create_inbound_session(cfg, alice.acct.curve25519_key(), &m)
            .is_err());
    }
}

#[test]
fn s12_a_classical_first_message_is_refused_by_the_responder_and_spends_nothing() {
    let (alice, mut bob) = pair();
    let otk = bob.acct.generate_one_time_keys(1).created[0];
    bob.acct.mark_keys_as_published();
    let (id, _, _) = bob.kem(false);
    let mut classical = alice
        .acct
        .create_outbound_session(SessionConfig::version_2(), bob.acct.curve25519_key(), otk)
        .unwrap();
    let OlmMessage::PreKey(m) = classical.encrypt("room key").unwrap() else {
        unreachable!()
    };
    let before = spendable(&bob, &id);
    // Whatever kid and ciphertext ride along, the classical message is not opened.
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &[0u8; KEM_CIPHERTEXT_LEN]).unwrap_err(),
        Error::FirstMessage
    );
    assert_eq!(spendable(&bob, &id), before);
}

#[test]
fn s12_the_crate_never_makes_a_classical_session() {
    // Source guard: the only ways vodozemac makes an Olm session from a classical key agreement are
    // `Account::create_outbound_session` and `Account::create_inbound_session`. Neither appears in the crate.
    for file in [
        "lib.rs",
        "schedule.rs",
        "kem.rs",
        "event.rs",
        "web.rs",
        "kat.rs",
        "vectors.rs",
    ] {
        let src =
            std::fs::read_to_string(format!("{}/src/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let code: String = src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for call in [
            "create_outbound_session",
            "create_inbound_session",
            "version_1()",
            "to_dehydrated_device",
            "from_dehydrated_device",
        ] {
            assert!(!code.contains(call), "src/{file} calls {call}");
        }
    }
}

// ---- the objects passed together come from one device; LP limits ---------------------------

#[test]
fn objects_verified_against_different_devices_are_refused() {
    let (alice, mut bob) = pair();
    let mut carol = Dev::new("@c:z", "C");
    let (bdev, cdev) = (bob.verified(), carol.verified());
    let otk_b = CurveOneTimeKey::from_signed_json(&bob.otk(), &bdev).unwrap();
    let otk_c = CurveOneTimeKey::from_signed_json(&carol.otk(), &cdev).unwrap();
    let (id_b, obj_b, _) = bob.kem(false);
    let (id_c, obj_c, _) = carol.kem(false);
    let kem_b = KemPrekey::from_signed_json(&obj_b, &id_b, &bdev).unwrap();
    let kem_c = KemPrekey::from_signed_json(&obj_c, &id_c, &cdev).unwrap();
    assert_eq!(
        create_outbound(&alice.acct, "@a:x", "A", &bdev, &otk_c, &kem_b).unwrap_err(),
        Error::ObjectsFromDifferentDevices
    );
    assert_eq!(
        create_outbound(&alice.acct, "@a:x", "A", &bdev, &otk_b, &kem_c).unwrap_err(),
        Error::ObjectsFromDifferentDevices
    );
}

#[test]
fn a_field_too_long_for_lp_is_refused() {
    let (alice, _) = pair();
    let long = format!("@{}:y", "b".repeat(65_536));
    let mut bob = Dev::new(&long, "B");
    let dev = bob.verified();
    let otk = CurveOneTimeKey::from_signed_json(&bob.otk(), &dev).unwrap();
    let (id, obj, _) = bob.kem(false);
    let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
    assert_eq!(
        create_outbound(&alice.acct, "@a:x", "A", &dev, &otk, &kem).unwrap_err(),
        Error::FieldTooLong
    );
}
