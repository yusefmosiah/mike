//! The initiator's sending side (section 8): `CT` kept in the session record
//! until a reply, `x.kem` on every pre-key message and on none after, through
//! `event::encrypt`, and the record's stored form with and without `CT`.
mod common;

use common::*;
use pqolm::event::{encrypt, parse_content, Incoming, ToDeviceContent};
use pqolm::*;
use serde_json::{json, Value};
use vodozemac::olm::{OlmMessage, Session};

fn content_json(c: &ToDeviceContent) -> String {
    let mut v = serde_json::to_value(c).unwrap();
    v["algorithm"] = ALGORITHM.into();
    v.to_string()
}

#[test]
fn the_initiators_record_holds_ct_and_the_responders_does_not() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, false, false);
    assert_eq!(
        o.record.kem_ciphertext.as_deref(),
        Some(&o.kem_ciphertext[..])
    );
    let inbound = accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
    assert_eq!(inbound.record.kem_ciphertext, None);
    assert!(inbound.record.to_json().get("kem_ciphertext").is_none());
    // Stored and read back, through to_json and serde alike.
    let stored = o.record.to_json();
    assert_eq!(
        stored["kem_ciphertext"],
        vodozemac::base64_encode(&o.kem_ciphertext)
    );
    assert_eq!(serde_json::to_value(&o.record).unwrap(), stored);
    assert_eq!(SessionRecord::from_json(&stored).unwrap(), o.record);
    assert_eq!(
        serde_json::from_value::<SessionRecord>(stored).unwrap(),
        o.record
    );
}

#[test]
fn a_record_with_a_bad_ct_or_a_responder_holding_one_is_refused() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, _, _) = start(&alice, &mut bob, false, false);
    let good = o.record.to_json();
    let short = vodozemac::base64_encode(&o.kem_ciphertext[1..]);
    for (name, edit) in [
        ("short", json!({ "kem_ciphertext": short })),
        ("not base64", json!({ "kem_ciphertext": "!!" })),
        ("not a string", json!({ "kem_ciphertext": 3 })),
        ("responder", json!({ "role": "responder" })),
    ] {
        let mut v = good.clone();
        for (k, x) in edit.as_object().unwrap() {
            v[k] = x.clone();
        }
        assert_eq!(
            SessionRecord::from_json(&v).unwrap_err(),
            Error::Malformed("session record"),
            "{name}"
        );
        assert!(
            serde_json::from_value::<SessionRecord>(v).is_err(),
            "{name}"
        );
    }
    // `null` is not absence.
    let mut v = good.clone();
    v["kem_ciphertext"] = Value::Null;
    let read = SessionRecord::from_json(&v).unwrap();
    assert_eq!(read.kem_ciphertext, None);
}

#[test]
fn x_kem_goes_with_every_pre_key_message_and_is_dropped_after_a_reply() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (outbound, _, _) = start(&alice, &mut bob, true, true);
    let Outbound {
        mut session,
        mut record,
        kem_ciphertext,
    } = outbound;
    let own = alice.acct.curve25519_key();
    // Three pre-key messages, each with `x.kem`, the record unchanged.
    let mut sent = vec![];
    for text in ["one", "two", "three"] {
        let c = encrypt(&mut session, &mut record, own, text.as_bytes(), None).unwrap();
        assert!(matches!(c.message, OlmMessage::PreKey(_)));
        let kem = c.kem.clone().unwrap();
        assert_eq!(
            (kem.key_id.as_str(), &kem.ciphertext),
            (record.kem_key_id.as_str(), &kem_ciphertext)
        );
        assert_eq!(c.recipient_key, bob.acct.curve25519_key());
        sent.push(content_json(&c));
    }
    // Across a restart: the session and its record pickled and read back.
    let pickle = serde_json::to_string(&session.pickle()).unwrap();
    let stored = record.to_json();
    let mut session = Session::from_pickle(serde_json::from_str(&pickle).unwrap());
    let mut record = SessionRecord::from_json(&stored).unwrap();
    let again = encrypt(&mut session, &mut record, own, b"four", None).unwrap();
    assert!(again.kem.is_some());
    sent.push(content_json(&again));

    // The responder accepts the first content and opens the others.
    let bob_key = bob.acct.curve25519_key();
    let Incoming::PreKey { message, kem, .. } = parse_content(&sent[0], &bob_key).unwrap() else {
        panic!("not a pre-key message")
    };
    let kem = kem.unwrap();
    let mut inbound = accept(&alice, &mut bob, &message, &kem.key_id, &kem.ciphertext).unwrap();
    assert_eq!(inbound.plaintext.as_slice(), b"one");
    for (content, text) in sent[1..].iter().zip(["two", "three", "four"]) {
        let Incoming::PreKey { message, .. } = parse_content(content, &bob_key).unwrap() else {
            panic!("not a pre-key message")
        };
        let m = OlmMessage::PreKey(message);
        assert_eq!(inbound.session.decrypt(&m).unwrap(), text.as_bytes());
    }

    // A reply: from then on, normal messages without `x.kem`, and the record
    // forgets `CT`.
    let reply = inbound.session.encrypt("ack").unwrap();
    assert_eq!(session.decrypt(&reply).unwrap(), b"ack");
    assert!(record.kem_ciphertext.is_some(), "forgotten when next used");
    let normal = encrypt(&mut session, &mut record, own, b"five", Some("id".into())).unwrap();
    assert!(matches!(normal.message, OlmMessage::Normal(_)));
    assert_eq!(normal.kem, None);
    assert_eq!(normal.message_id.as_deref(), Some("id"));
    assert_eq!(record.kem_ciphertext, None);
    assert!(record.can_send(&session), "answered: no CT needed");
    assert!(inbound.record.can_send(&inbound.session));
    assert!(record.to_json().get("kem_ciphertext").is_none());
    assert_eq!(
        inbound.session.decrypt(&normal.message).unwrap(),
        b"five".as_slice()
    );
    // And it is not set again.
    assert!(!record.forget_kem_ciphertext_if_answered(&session));
}

#[test]
fn a_pre_key_message_without_ct_is_refused_before_the_ratchet_moves() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, _, _) = start(&alice, &mut bob, false, false);
    let Outbound {
        mut session,
        mut record,
        ..
    } = o;
    assert!(record.can_send(&session));
    record.kem_ciphertext = None;
    assert!(!record.can_send(&session), "lost CT: to be replaced");
    let before = serde_json::to_string(&session.pickle()).unwrap();
    let own = alice.acct.curve25519_key();
    assert_eq!(
        encrypt(&mut session, &mut record, own, b"x", None).unwrap_err(),
        Error::MissingKem
    );
    assert_eq!(serde_json::to_string(&session.pickle()).unwrap(), before);
}
