//! The pickles: the prekey store (alone and with its account), and the
//! session record. Round trips of a store in the middle of its life,
//! refusal of unknown versions and malformed pickles, and the consistency
//! check between the store and the account.
mod common;

use common::*;
use pqolm::*;
use serde_json::{json, Value};
use vodozemac::olm::{OlmMessage, PreKeyMessage, Session};

/// A sent first message, kept to replay later.
struct Sent {
    m: PreKeyMessage,
    id: String,
    ct: Vec<u8>,
}

fn send(alice: &Dev, bob: &mut Dev, last_resort: bool, fallback: bool) -> Sent {
    let (o, m, id) = start(alice, bob, last_resort, fallback);
    Sent {
        m,
        id,
        ct: o.kem_ciphertext,
    }
}

/// A responder part way through its life: one-time prekeys published,
/// spent and unpublished; two generations of the reusable pair, the older in
/// its grace period; replay entries under both last-resort prekeys. Returns
/// the accepted messages, to replay against a restored copy.
fn mid_life() -> (Dev, Dev, Vec<Sent>) {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    for _ in 0..5 {
        bob.store.generate_one_time_prekey(NOW).unwrap();
    }
    bob.store.mark_published();
    let mut accepted = Vec::new();
    // Generation 1: used by two exchanges, then replaced.
    for (lr, fb) in [(true, true), (true, false), (false, true), (false, false)] {
        let s = send(&alice, &mut bob, lr, fb);
        accept(&alice, &mut bob, &s.m, &s.id, &s.ct).unwrap();
        accepted.push(s);
    }
    let first = bob.store.current_last_resort_id().unwrap().to_owned();
    assert_eq!(bob.store.replay_record_len(&first), 2);
    bob.store
        .rotate_reusable_keys(&mut bob.acct, NOW + 100)
        .unwrap();
    bob.acct.mark_keys_as_published();
    bob.store.mark_published();
    // Generation 2: one exchange.
    let s = send(&alice, &mut bob, true, true);
    accept(&alice, &mut bob, &s.m, &s.id, &s.ct).unwrap();
    accepted.push(s);
    // Two one-time prekeys made but not yet published.
    bob.store.generate_one_time_prekey(NOW + 200).unwrap();
    bob.store.generate_one_time_prekey(NOW + 200).unwrap();
    (alice, bob, accepted)
}

fn json_of(bob: &Dev) -> String {
    pickle_device(&bob.acct, &bob.store)
        .to_json()
        .unwrap()
        .to_string()
}

#[test]
fn a_store_mid_life_round_trips_exactly() {
    let (alice, bob, accepted) = mid_life();
    assert_eq!(bob.store.last_resort_ids().len(), 2);
    assert!(fallback_keys(&bob.acct).previous.is_some());
    let saved = json_of(&bob);

    let (acct, store) = unpickle_device(DevicePickle::from_json(&saved).unwrap()).unwrap();
    let mut restored = Dev {
        acct,
        user: bob.user.clone(),
        device: bob.device.clone(),
        store,
    };
    assert_eq!(json_of(&restored), saved, "byte for byte");
    assert_eq!(restored.store.len(), bob.store.len());
    assert_eq!(
        restored.store.last_resort_ids(),
        bob.store.last_resort_ids()
    );
    assert_eq!(
        restored.store.unpublished_ids(),
        bob.store.unpublished_ids()
    );
    assert_eq!(restored.store.unpublished_ids().len(), 2);
    for id in bob.store.last_resort_ids() {
        assert_eq!(
            restored.store.replay_record_len(&id),
            bob.store.replay_record_len(&id)
        );
        assert_eq!(restored.store.kem_public(&id), bob.kem_public(&id));
    }
    assert_eq!(restored.store.next_deadline(), bob.store.next_deadline());
    assert_eq!(
        restored.store.rotation_due(NOW + 200),
        Some(RotationReason::Used)
    );
    assert_eq!(fallback_keys(&restored.acct), fallback_keys(&bob.acct));

    // Every accepted message is still refused, each at its own step.
    for s in &accepted {
        let err = accept(&alice, &mut restored, &s.m, &s.id, &s.ct).unwrap_err();
        assert!(
            matches!(err, Error::Replay | Error::UnknownKemPrekey),
            "{err:?}"
        );
    }
    // The previous pair still accepts a new exchange in its grace period.
    let old = restored.store.last_resort_ids()[0].clone();
    let carol = Dev::new("@c:z", "C");
    let dev = restored.verified();
    let otk = CurveOneTimeKey::from_signed_json(&restored.otk(), &dev).unwrap();
    let obj = restored
        .store
        .signed_prekey(&restored.acct, "@b:y", "B", &old)
        .unwrap()[format!("{KEM_KEY_ALGORITHM}:{old}")]
    .to_string();
    let kem = KemPrekey::from_signed_json(&obj, &old, &dev).unwrap();
    let mut o = create_outbound(&carol.acct, "@c:z", "C", &dev, &otk, &kem).unwrap();
    let m = first(&mut o, "in flight");
    let i = accept(&carol, &mut restored, &m, &old, &o.kem_ciphertext).unwrap();
    assert_eq!(i.plaintext.as_slice(), b"in flight");
    assert_eq!(restored.store.replay_record_len(&old), 3);
}

trait KemPublic {
    fn kem_public(&self, id: &str) -> Vec<u8>;
}
impl KemPublic for PrekeyStore {
    fn kem_public(&self, id: &str) -> Vec<u8> {
        let acct = vodozemac::olm::Account::new();
        let v = self.signed_prekey(&acct, "@b:y", "B", id).unwrap();
        vodozemac::base64_decode(
            v[format!("{KEM_KEY_ALGORITHM}:{id}")]["key"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    }
}

#[test]
fn the_store_pickle_alone_round_trips_beside_the_account_pickle() {
    let (_, bob, _) = mid_life();
    let json = bob.store.pickle().to_json().unwrap();
    let pickle = PrekeyStorePickle::from_json(&json).unwrap();
    let store: PrekeyStore = PrekeyStore::from_pickle(pickle, &bob.acct).unwrap();
    assert_eq!(*store.pickle().to_json().unwrap(), *json);
    // Through serde directly, as a client's own pickle struct would hold it.
    let via_serde: PrekeyStorePickle = serde_json::from_str(&json).unwrap();
    let store: PrekeyStore = PrekeyStore::from_pickle(via_serde, &bob.acct).unwrap();
    assert_eq!(*store.pickle().to_json().unwrap(), *json);
}

#[test]
fn the_pickle_holds_each_seed_as_64_bytes_and_the_replay_record_as_entries() {
    let (_, bob, _) = mid_life();
    let v: Value = serde_json::from_str(&bob.store.pickle().to_json().unwrap()).unwrap();
    assert_eq!(v["version"], json!(PREKEY_STORE_PICKLE_VERSION));
    let prekeys = v["prekeys"].as_array().unwrap();
    assert_eq!(prekeys.len(), bob.store.len());
    for p in prekeys {
        assert_eq!(p["seed"].as_array().unwrap().len(), 64);
        if let Some(lr) = p["last_resort"].as_object() {
            let replay = vodozemac::base64_decode(lr["replay"].as_str().unwrap()).unwrap();
            assert_eq!(
                replay.len(),
                32 * bob.store.replay_record_len(p["key_id"].as_str().unwrap())
            );
        }
    }
}

type Edit = Box<dyn Fn(&mut Value)>;

fn edit(json: &str, f: impl FnOnce(&mut Value)) -> String {
    let mut v: Value = serde_json::from_str(json).unwrap();
    f(&mut v);
    v.to_string()
}

#[test]
fn an_unknown_pickle_version_is_refused_not_defaulted() {
    let (_, bob, _) = mid_life();
    let store = bob.store.pickle().to_json().unwrap();
    let device = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    for v in [0, 2, 99] {
        let s = edit(&store, |j| j["version"] = json!(v));
        assert_eq!(
            PrekeyStorePickle::from_json(&s).unwrap_err(),
            Error::UnknownPickleVersion(v)
        );
        let err = serde_json::from_str::<PrekeyStorePickle>(&s)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown pickle version"), "{err}");
        let d = edit(&device, |j| j["version"] = json!(v));
        assert_eq!(
            DevicePickle::from_json(&d).unwrap_err(),
            Error::UnknownPickleVersion(v)
        );
        // The device pickle reads the store's own version too.
        let inner = edit(&device, |j| j["prekeys"]["version"] = json!(v));
        assert_eq!(
            DevicePickle::from_json(&inner).unwrap_err(),
            Error::Malformed("device pickle")
        );
    }
    let missing = edit(&store, |j| {
        j.as_object_mut().unwrap().remove("version");
    });
    assert_eq!(
        PrekeyStorePickle::from_json(&missing).unwrap_err(),
        Error::Malformed("pickle version")
    );
    assert!(serde_json::from_str::<PrekeyStorePickle>(&missing).is_err());
}

#[test]
fn malformed_store_pickles_are_refused() {
    let (_, bob, _) = mid_life();
    let good = bob.store.pickle().to_json().unwrap();
    let lr_index = |v: &Value, retired: bool| {
        v["prekeys"]
            .as_array()
            .unwrap()
            .iter()
            .position(|p| {
                p["last_resort"].is_object() && p["last_resort"]["retired_at"].is_null() != retired
            })
            .unwrap()
    };
    let parse = |s: &str| -> Result<PrekeyStore, Error> {
        PrekeyStore::from_pickle(PrekeyStorePickle::from_json(s)?, &bob.acct)
    };
    let cases: Vec<(&str, String)> = vec![
        ("unknown member", edit(&good, |v| v["extra"] = json!(1))),
        (
            "unknown member in a prekey",
            edit(&good, |v| v["prekeys"][0]["extra"] = json!(1)),
        ),
        (
            "seed one byte short",
            edit(&good, |v| {
                v["prekeys"][0]["seed"].as_array_mut().unwrap().pop();
            }),
        ),
        (
            "seed one byte long",
            edit(&good, |v| {
                v["prekeys"][0]["seed"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(0));
            }),
        ),
        (
            "seed byte out of range",
            edit(&good, |v| v["prekeys"][0]["seed"][0] = json!(256)),
        ),
        (
            "a key id twice",
            edit(&good, |v| {
                let id = v["prekeys"][0]["key_id"].clone();
                v["prekeys"][1]["key_id"] = id;
            }),
        ),
        (
            "a counter twice",
            edit(&good, |v| {
                let made = v["prekeys"][0]["made"].clone();
                v["prekeys"][1]["made"] = made;
            }),
        ),
        (
            "a counter past the store's",
            edit(&good, |v| v["made"] = json!(1)),
        ),
        (
            "two current last-resort prekeys",
            edit(&good, |v| {
                let i = lr_index(v, true);
                v["prekeys"][i]["last_resort"]["retired_at"] = Value::Null;
            }),
        ),
        (
            "a previous pair with no current one",
            edit(&good, |v| {
                let i = lr_index(v, false);
                v["prekeys"].as_array_mut().unwrap().remove(i);
            }),
        ),
        (
            "replay entries out of order",
            edit(&good, |v| {
                let i = lr_index(v, true);
                let r = vodozemac::base64_decode(
                    v["prekeys"][i]["last_resort"]["replay"].as_str().unwrap(),
                )
                .unwrap();
                let swapped = [&r[32..64], &r[..32]].concat();
                v["prekeys"][i]["last_resort"]["replay"] = json!(vodozemac::base64_encode(swapped));
            }),
        ),
        (
            "a replay record of 10,001 entries",
            edit(&good, |v| {
                let i = lr_index(v, false);
                let entries: Vec<u8> = (0..=MAX_REPLAY_RECORD as u32)
                    .flat_map(|n| {
                        let mut e = [0u8; 32];
                        e[..4].copy_from_slice(&n.to_be_bytes());
                        e
                    })
                    .collect();
                v["prekeys"][i]["last_resort"]["replay"] = json!(vodozemac::base64_encode(entries));
            }),
        ),
        (
            "an undecodable fallback key",
            edit(&good, |v| {
                let i = lr_index(v, false);
                v["prekeys"][i]["last_resort"]["fallback_key"] = json!("not a key");
            }),
        ),
    ];
    for (name, s) in cases {
        assert!(
            matches!(parse(&s), Err(Error::Malformed(_))),
            "{name}: {:?}",
            parse(&s).map(|_| ())
        );
    }
    assert!(parse(&good).is_ok());
}

#[test]
fn a_store_and_an_account_that_disagree_are_refused() {
    let (_, bob, _) = mid_life();
    let json = bob.store.pickle().to_json().unwrap();
    let load = |acct: &vodozemac::olm::Account| -> Result<PrekeyStore, Error> {
        PrekeyStore::from_pickle(PrekeyStorePickle::from_json(&json).unwrap(), acct)
    };
    assert!(load(&bob.acct).is_ok());
    // Another device's account.
    assert_eq!(
        load(&Dev::new("@b:y", "B").acct).unwrap_err(),
        Error::Inconsistent("current fallback key")
    );
    // The right account, after a fallback key was made behind the store's back.
    let mut moved = vodozemac::olm::Account::from_pickle(bob.acct.pickle());
    moved.generate_fallback_key();
    assert_eq!(
        load(&moved).unwrap_err(),
        Error::Inconsistent("current fallback key")
    );
    // ... or the previous one forgotten behind its back.
    let mut forgot = vodozemac::olm::Account::from_pickle(bob.acct.pickle());
    forgot.forget_fallback_key();
    assert_eq!(
        load(&forgot).unwrap_err(),
        Error::Inconsistent("previous fallback key")
    );
    // The same through the device pickle: a swapped account is refused.
    let mut device: Value =
        serde_json::from_str(&pickle_device(&bob.acct, &bob.store).to_json().unwrap()).unwrap();
    device["account"] = serde_json::to_value(forgot.pickle()).unwrap();
    let refused = unpickle_device::<pqolm::kem::DefaultKem>(
        DevicePickle::from_json(&device.to_string()).unwrap(),
    )
    .map(|_| ());
    assert_eq!(refused, Err(Error::Inconsistent("previous fallback key")));
}

// ---- the session record -----------------------------------------------------------------

#[test]
fn a_session_record_round_trips_and_its_session_resumes() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (mut o, m, id) = start(&alice, &mut bob, true, true);
    let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    // What the caller stores, as JSON text.
    let stored_record = serde_json::to_string(p.record()).unwrap();
    let stored_session = serde_json::to_string(&p.session_pickle()).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored_record).unwrap(),
        p.record().to_json(),
        "serde and to_json write the same form"
    );
    let record = p.record().clone();
    p.commit(&mut bob.acct, &mut bob.store).unwrap();

    let read: SessionRecord = serde_json::from_str(&stored_record).unwrap();
    assert_eq!(read, record);
    assert_eq!(SessionRecord::from_json(&record.to_json()).unwrap(), record);
    // Olm v2 sessions made from root key material resume from their pickle.
    let mut session = Session::from_pickle(serde_json::from_str(&stored_session).unwrap());
    let reply = session.encrypt("ack").unwrap();
    assert_eq!(o.session.decrypt(&reply).unwrap(), b"ack");
    let next = o.session.encrypt("after the ratchet").unwrap();
    assert!(matches!(next, OlmMessage::Normal(_)));
    assert_eq!(session.decrypt(&next).unwrap(), b"after the ratchet");
    // The initiator's record too.
    assert_eq!(
        SessionRecord::from_json(&o.record.to_json()).unwrap(),
        o.record
    );
}

#[test]
fn a_malformed_or_foreign_session_record_is_refused() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, _, _) = start(&alice, &mut bob, false, false);
    let good = o.record.to_json();
    let with = |f: &dyn Fn(&mut Value)| {
        let mut v = good.clone();
        f(&mut v);
        SessionRecord::from_json(&v)
    };
    for algorithm in [
        json!("m.olm.v1.curve25519-aes-sha2"),
        json!("x.olm-mlkem768.v2"),
        json!(null),
        json!(3),
    ] {
        assert_eq!(
            with(&|v| v["algorithm"] = algorithm.clone()).unwrap_err(),
            Error::WrongAlgorithm
        );
    }
    let malformed: Vec<(&str, Edit)> = vec![
        ("unknown member", Box::new(|v| v["extra"] = json!(1))),
        (
            "missing member",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("kem_key_id");
            }),
        ),
        ("role", Box::new(|v| v["role"] = json!("observer"))),
        ("flag", Box::new(|v| v["kem_last_resort"] = json!("yes"))),
        (
            "curve key",
            Box::new(|v| v["peer_curve25519"] = json!("AAAA")),
        ),
        ("signing key", Box::new(|v| v["peer_ed25519"] = json!(""))),
    ];
    for (name, f) in malformed {
        assert_eq!(
            with(&*f).unwrap_err(),
            Error::Malformed("session record"),
            "{name}"
        );
        let mut v = good.clone();
        f(&mut v);
        assert!(
            serde_json::from_value::<SessionRecord>(v).is_err(),
            "{name}"
        );
    }
}
