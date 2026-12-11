//! `m.room.encrypted` to-device content under the hybrid session algorithm,
//! against the session set-up crate's own content builder and parser.

use matrix_sdk_crypto::types::events::room::encrypted::ToDeviceEncryptedEventContent;
use serde_json::Value;
use vodozemac::{
    Curve25519PublicKey,
    olm::{Account, OlmMessage, SessionConfig},
};

/// A pre-key message from Alice to Bob and Bob's normal reply, with the keys
/// they were sent between.
fn messages() -> (
    Curve25519PublicKey,
    Curve25519PublicKey,
    OlmMessage,
    OlmMessage,
) {
    let alice = Account::new();
    let mut bob = Account::new();
    bob.generate_one_time_keys(1);
    let otk = *bob.one_time_keys().values().next().unwrap();
    let (a, b) = (alice.curve25519_key(), bob.curve25519_key());
    let mut out = alice
        .create_outbound_session(SessionConfig::version_2(), b, otk)
        .unwrap();
    let pre_key = out.encrypt("first").unwrap();
    let OlmMessage::PreKey(m) = &pre_key else {
        panic!("not a pre-key message")
    };
    let mut inb = bob
        .create_inbound_session(SessionConfig::version_2(), a, m)
        .unwrap();
    let normal = inb.session.encrypt("reply").unwrap();
    assert!(matches!(normal, OlmMessage::Normal(_)));
    (a, b, pre_key, normal)
}

fn kem_ciphertext() -> Vec<u8> {
    (0..pqolm::KEM_CIPHERTEXT_LEN).map(|i| i as u8).collect()
}

fn parse(v: &Value) -> serde_json::Result<ToDeviceEncryptedEventContent> {
    serde_json::from_value(v.clone())
}

#[cfg(not(feature = "x-hybrid-olm"))]
#[test]
fn test_hybrid_content_is_unknown_without_the_feature() {
    use pqolm::event::content;

    let (alice, bob, pre_key, _) = messages();
    let produced = content(&alice, &bob, &pre_key, Some(("kid1", &kem_ciphertext()))).unwrap();
    let parsed = parse(&produced).unwrap();
    assert!(matches!(parsed, ToDeviceEncryptedEventContent::Unknown(_)));
    assert_eq!(parsed.algorithm().as_str(), pqolm::ALGORITHM);
}

#[cfg(feature = "x-hybrid-olm")]
mod hybrid {
    use matrix_sdk_crypto::types::events::room::encrypted::{
        EncryptedToDeviceEvent, ToDeviceEncryptedEventContent,
    };
    use pqolm::event::{Incoming, content, parse_content};
    use serde_json::{Value, json};
    use vodozemac::olm::OlmMessage;

    use super::{kem_ciphertext, messages, parse};

    #[test]
    fn test_pre_key_content_round_trips_against_the_session_crate() {
        let (alice, bob, pre_key, _) = messages();
        let ct = kem_ciphertext();
        let produced = content(&alice, &bob, &pre_key, Some(("kid1", &ct))).unwrap();

        let parsed = parse(&produced).unwrap();
        assert_eq!(parsed.algorithm().as_str(), pqolm::ALGORITHM);
        let ToDeviceEncryptedEventContent::XOlmMlkem768V3(c) = &parsed else {
            panic!("not the hybrid variant: {parsed:?}")
        };
        assert_eq!((c.olm.sender_key, c.olm.recipient_key), (alice, bob));
        assert_eq!(c.olm.ciphertext, pre_key);
        let kem = c.kem.as_ref().unwrap();
        assert_eq!((kem.key_id.as_str(), &kem.ciphertext), ("kid1", &ct));

        // Byte for byte the content the crate produced, and the crate reads it
        // back as the same message.
        let ours = serde_json::to_string(&parsed).unwrap();
        assert_eq!(ours, serde_json::to_string(&produced).unwrap());
        let Incoming::PreKey {
            sender_key,
            message,
            kem: Some(kem),
        } = parse_content(&ours, &bob).unwrap()
        else {
            panic!("the crate did not read a pre-key message with x.kem")
        };
        assert_eq!(sender_key, alice);
        assert_eq!(OlmMessage::PreKey(message), pre_key);
        assert_eq!((kem.key_id.as_str(), kem.ciphertext), ("kid1", ct));

        // The same inside a to-device event.
        let event =
            json!({ "sender": "@alice:x", "type": "m.room.encrypted", "content": produced });
        let parsed: EncryptedToDeviceEvent = serde_json::from_value(event.clone()).unwrap();
        assert_eq!(parsed.algorithm().as_str(), pqolm::ALGORITHM);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), event);
    }

    #[test]
    fn test_normal_content_round_trips_against_the_session_crate() {
        let (alice, bob, _, normal) = messages();
        let produced = content(&bob, &alice, &normal, None).unwrap();

        let parsed = parse(&produced).unwrap();
        let ToDeviceEncryptedEventContent::XOlmMlkem768V3(c) = &parsed else {
            panic!("not the hybrid variant: {parsed:?}")
        };
        assert_eq!(c.olm.ciphertext, normal);
        assert!(c.kem.is_none());

        let ours = serde_json::to_string(&parsed).unwrap();
        assert_eq!(ours, serde_json::to_string(&produced).unwrap());
        assert!(!ours.contains(pqolm::KEM_CONTENT_FIELD));
        let Incoming::Normal { message, .. } = parse_content(&ours, &alice).unwrap() else {
            panic!("the crate did not read a normal message")
        };
        assert_eq!(message, normal);
    }

    #[test]
    fn test_content_with_a_malformed_x_kem_is_refused() {
        let (alice, bob, pre_key, normal) = messages();
        let ct = kem_ciphertext();
        let good = content(&alice, &bob, &pre_key, Some(("kid1", &ct))).unwrap();
        assert!(parse(&good).is_ok());

        let field = pqolm::KEM_CONTENT_FIELD;
        let with_kem = |kem: Value| {
            let mut v = good.clone();
            v[field] = kem;
            v
        };
        let short = vodozemac::base64_encode(&ct[1..]);
        let full = vodozemac::base64_encode(&ct);
        let bad = [
            with_kem(Value::Null),
            with_kem(json!("kid1")),
            with_kem(json!({ "ciphertext": full })),
            with_kem(json!({ "key_id": "kid1" })),
            with_kem(json!({ "key_id": 1, "ciphertext": full })),
            with_kem(json!({ "key_id": "kid1", "ciphertext": "not base64!" })),
            with_kem(json!({ "key_id": "kid1", "ciphertext": short })),
            with_kem(json!({ "key_id": "kid1", "ciphertext": full, "extra": 1 })),
            // x.kem on a normal message.
            {
                let mut v = content(&bob, &alice, &normal, None).unwrap();
                v[field] = good[field].clone();
                v
            },
        ];
        for v in bad {
            // An error, never a classical (or any other) content.
            assert!(parse(&v).is_err(), "accepted {v}");
        }

        // A pre-key message without x.kem is read as one (the crate reads it
        // the same way); whether a session may open it is decided later.
        let mut v = good.clone();
        v.as_object_mut().unwrap().remove(field);
        let ToDeviceEncryptedEventContent::XOlmMlkem768V3(c) = parse(&v).unwrap() else {
            panic!("not the hybrid variant")
        };
        assert!(c.kem.is_none());
        assert!(matches!(
            parse_content(&v.to_string(), &bob).unwrap(),
            Incoming::PreKey { kem: None, .. }
        ));
    }
}
