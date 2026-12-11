//! Section 8's content as a serde type (`event::ToDeviceContent`), and its
//! agreement with `event::parse_content` and `event::content`.

use pqolm::event::{content, parse_content, Incoming, KemFields, ToDeviceContent};
use pqolm::{Error, ALGORITHM, KEM_CIPHERTEXT_LEN, KEM_CONTENT_FIELD};
use serde_json::{json, Value};
use vodozemac::{
    olm::{Account, OlmMessage, SessionConfig},
    Curve25519PublicKey,
};

/// A pre-key message from A to B and B's normal reply, with A's and B's keys.
fn messages() -> (
    Curve25519PublicKey,
    Curve25519PublicKey,
    OlmMessage,
    OlmMessage,
) {
    let a = Account::new();
    let mut b = Account::new();
    b.generate_one_time_keys(1);
    let otk = *b.one_time_keys().values().next().unwrap();
    let mut out = a
        .create_outbound_session(SessionConfig::version_2(), b.curve25519_key(), otk)
        .unwrap();
    let pre_key = out.encrypt("first").unwrap();
    let OlmMessage::PreKey(m) = &pre_key else {
        panic!("not a pre-key message")
    };
    let mut inb = b
        .create_inbound_session(SessionConfig::version_2(), a.curve25519_key(), m)
        .unwrap();
    let normal = inb.session.encrypt("reply").unwrap();
    (a.curve25519_key(), b.curve25519_key(), pre_key, normal)
}

fn ct() -> Vec<u8> {
    (0..KEM_CIPHERTEXT_LEN).map(|i| i as u8).collect()
}

/// The content without its `algorithm`, as a client library's event type
/// hands it to the serde type.
fn body(v: &Value) -> Value {
    let mut v = v.clone();
    v.as_object_mut().unwrap().remove("algorithm");
    v
}

fn read(v: &Value) -> Result<ToDeviceContent, serde_json::Error> {
    serde_json::from_value(body(v))
}

#[test]
fn pre_key_content_round_trips_byte_for_byte() {
    let (a, b, pre_key, _) = messages();
    let built = content(&a, &b, &pre_key, Some(("kid1", &ct()))).unwrap();
    let c = read(&built).unwrap();
    assert_eq!(
        c,
        ToDeviceContent {
            sender_key: a,
            recipient_key: b,
            message: pre_key.clone(),
            message_id: None,
            kem: Some(KemFields {
                key_id: "kid1".into(),
                ciphertext: ct()
            }),
        }
    );
    assert_eq!(serde_json::to_value(&c).unwrap(), body(&built));
    // The serde member is the crate's own name for it.
    assert!(serde_json::to_value(&c)
        .unwrap()
        .get(KEM_CONTENT_FIELD)
        .is_some());
    let Incoming::PreKey {
        sender_key,
        message,
        kem: Some(kem),
    } = parse_content(&built.to_string(), &b).unwrap()
    else {
        panic!("not a pre-key message with x.kem")
    };
    assert_eq!(
        (sender_key, OlmMessage::PreKey(message), kem),
        (a, pre_key, c.kem.unwrap())
    );
}

#[test]
fn normal_content_round_trips_and_keeps_the_message_id() {
    let (a, b, _, normal) = messages();
    let mut built = content(&b, &a, &normal, None).unwrap();
    built["org.matrix.msgid"] = json!("m1");
    let c = read(&built).unwrap();
    assert_eq!(
        (&c.message, c.message_id.as_deref(), &c.kem),
        (&normal, Some("m1"), &None)
    );
    assert_eq!(serde_json::to_value(&c).unwrap(), body(&built));
    assert!(matches!(
        parse_content(&built.to_string(), &a).unwrap(),
        Incoming::Normal { .. }
    ));
}

/// Every malformed content: the serde type and `parse_content` refuse it
/// alike, with the step's own error where it has one.
#[test]
fn the_serde_type_and_parse_content_refuse_the_same_contents() {
    let (a, b, pre_key, normal) = messages();
    let good = content(&a, &b, &pre_key, Some(("kid1", &ct()))).unwrap();
    let with_kem = |kem: Value| {
        let mut v = good.clone();
        v[KEM_CONTENT_FIELD] = kem;
        v
    };
    let full = vodozemac::base64_encode(ct());
    let short = vodozemac::base64_encode(&ct()[1..]);
    let long = vodozemac::base64_encode([ct(), vec![0]].concat());
    let normal_with_kem = {
        let mut v = content(&b, &a, &normal, None).unwrap();
        v[KEM_CONTENT_FIELD] = good[KEM_CONTENT_FIELD].clone();
        v
    };
    let two_recipients = {
        let mut v = good.clone();
        let entry = v["ciphertext"][b.to_base64()].clone();
        v["ciphertext"][a.to_base64()] = entry;
        v
    };
    let bad_recipient = {
        let mut v = good.clone();
        let entry = v["ciphertext"][b.to_base64()].clone();
        v["ciphertext"] = json!({ "not a key": entry });
        v
    };
    let no_ciphertext = {
        let mut v = good.clone();
        v["ciphertext"] = json!({});
        v
    };
    let cases: Vec<(Value, Error)> = vec![
        (with_kem(Value::Null), Error::Malformed("content")),
        (with_kem(json!("kid1")), Error::Malformed("content")),
        (
            with_kem(json!({ "ciphertext": full })),
            Error::Malformed("content"),
        ),
        (
            with_kem(json!({ "key_id": "kid1" })),
            Error::Malformed("content"),
        ),
        (
            with_kem(json!({ "key_id": 1, "ciphertext": full })),
            Error::Malformed("content"),
        ),
        (
            with_kem(json!({ "key_id": "kid1", "ciphertext": "not base64!" })),
            Error::Malformed("content"),
        ),
        (
            with_kem(json!({ "key_id": "kid1", "ciphertext": full, "extra": 1 })),
            Error::Malformed("content"),
        ),
        (
            with_kem(json!({ "key_id": "kid1", "ciphertext": short })),
            Error::BadKemCiphertextLength,
        ),
        (
            with_kem(json!({ "key_id": "kid1", "ciphertext": long })),
            Error::BadKemCiphertextLength,
        ),
        (
            normal_with_kem,
            Error::Malformed("x.kem on a normal message"),
        ),
        (
            two_recipients,
            Error::Malformed("ciphertext: not exactly one message"),
        ),
        (
            no_ciphertext,
            Error::Malformed("ciphertext: not exactly one message"),
        ),
        (bad_recipient, Error::Malformed("ciphertext: recipient key")),
    ];
    for (v, error) in cases {
        assert!(read(&v).is_err(), "the serde type accepted {v}");
        let own = if v["sender_key"] == json!(b.to_base64()) {
            a
        } else {
            b
        };
        assert_eq!(
            parse_content(&v.to_string(), &own).unwrap_err(),
            error,
            "{v}"
        );
    }
}

#[test]
fn a_pre_key_message_without_x_kem_is_read_by_both_and_refused_later() {
    let (a, b, pre_key, _) = messages();
    let mut v = content(&a, &b, &pre_key, Some(("kid1", &ct()))).unwrap();
    v.as_object_mut().unwrap().remove(KEM_CONTENT_FIELD);
    assert_eq!(read(&v).unwrap().kem, None);
    let incoming = parse_content(&v.to_string(), &b).unwrap();
    assert_eq!(incoming.require_kem().unwrap_err(), Error::MissingKem);
}

#[test]
fn parse_content_refuses_content_for_another_device_and_other_algorithms() {
    let (a, b, pre_key, _) = messages();
    let v = content(&a, &b, &pre_key, Some(("kid1", &ct()))).unwrap();
    assert_eq!(
        parse_content(&v.to_string(), &a).unwrap_err(),
        Error::Malformed("no ciphertext for this device")
    );
    let mut other = v.clone();
    other["algorithm"] = json!("m.olm.v1.curve25519-aes-sha2");
    assert_eq!(
        parse_content(&other.to_string(), &b).unwrap_err(),
        Error::WrongAlgorithm
    );
    assert_eq!(v["algorithm"], json!(ALGORITHM));
    // Other members of the content are ignored, as Matrix clients ignore them.
    let mut extra = v.clone();
    extra["unrelated"] = json!(1);
    assert!(read(&extra).is_ok());
    assert!(parse_content(&extra.to_string(), &b).is_ok());
}
