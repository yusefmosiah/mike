//! The pickles: the prekey store (alone and with its account), and the
//! session record. Round trips of a store in the middle of its life,
//! refusal of unknown versions and malformed or out-of-range pickles, a
//! store beside another account, a fallback key moved behind the store's
//! back (loads, and asks for retirement), replay records kept outside the
//! pickle, and the generation counter.
mod common;

use common::*;
use pqolm::*;
use serde_json::{json, Value};
use vodozemac::olm::{Account, OlmMessage, PreKeyMessage, Session};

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
    bob.store.mark_published().unwrap();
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
    bob.store.mark_published().unwrap();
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
    assert!(fallback_keys(&bob.acct).unwrap().previous.is_some());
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
        assert_eq!(restored.kem_public(&id), bob.kem_public(&id));
    }
    assert_eq!(restored.store.next_deadline(), bob.store.next_deadline());
    assert_eq!(
        restored.store.rotation_due(NOW + 200),
        Some(RotationReason::Used)
    );
    assert_eq!(
        fallback_keys(&restored.acct).unwrap(),
        fallback_keys(&bob.acct).unwrap()
    );
    assert!(!restored.store.needs_retirement());
    assert_eq!(restored.store.generation(), bob.store.generation());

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
            "the creation counter at u64::MAX",
            edit(&good, |v| {
                v["made"] = json!(u64::MAX);
                v["prekeys"][0]["made"] = json!(u64::MAX);
            }),
        ),
        (
            "the creation counter past 2^53 - 1",
            edit(&good, |v| v["made"] = json!(MAX_COUNTER + 1)),
        ),
        (
            "the generation past 2^53 - 1",
            edit(&good, |v| v["generation"] = json!(MAX_COUNTER + 1)),
        ),
        (
            "a prekey made at u64::MAX seconds",
            edit(&good, |v| v["prekeys"][0]["created_at"] = json!(u64::MAX)),
        ),
        (
            "a current pair made after year 9999",
            edit(&good, |v| {
                let i = lr_index(v, false);
                v["prekeys"][i]["created_at"] = json!(MAX_TIME + 1);
            }),
        ),
        (
            "a pair retired before it was made",
            edit(&good, |v| {
                let i = lr_index(v, true);
                let made = v["prekeys"][i]["created_at"].as_u64().unwrap();
                v["prekeys"][i]["last_resort"]["retired_at"] = json!(made - 1);
            }),
        ),
        (
            "a pair retired after year 9999",
            edit(&good, |v| {
                let i = lr_index(v, true);
                v["prekeys"][i]["last_resort"]["retired_at"] = json!(MAX_TIME + 1);
            }),
        ),
        (
            "replay entries counted but kept separately, loaded as inline",
            edit(&good, |v| {
                let i = lr_index(v, true);
                v["prekeys"][i]["last_resort"]["replay"] = Value::Null;
            }),
        ),
        (
            "a replay count past 10,000",
            edit(&good, |v| {
                let i = lr_index(v, true);
                v["prekeys"][i]["last_resort"]["replay_len"] = json!(MAX_REPLAY_RECORD + 1);
            }),
        ),
        (
            "an undecodable identity key",
            edit(&good, |v| v["identity"] = json!("not a key")),
        ),
        (
            "an undecodable write id",
            edit(&good, |v| v["writes"][0] = json!("AAAA")),
        ),
        (
            "a repeated write id",
            edit(&good, |v| {
                let first = v["writes"][0].clone();
                v["writes"].as_array_mut().unwrap().push(first);
            }),
        ),
        (
            "more write ids than the history keeps",
            edit(&good, |v| {
                v["writes"] = json!((0..=WRITE_HISTORY)
                    .map(|i| vodozemac::base64_encode([i as u8; 16]))
                    .collect::<Vec<_>>());
            }),
        ),
        (
            "an undecodable replay digest",
            edit(&good, |v| {
                let i = lr_index(v, true);
                v["prekeys"][i]["last_resort"]["replay_digest"] = json!("AAAA");
            }),
        ),
        (
            "a write id with base64 padding",
            edit(&good, |v| v["writes"][0] = json!(padded(&v["writes"][0]))),
        ),
        (
            "a replay digest with base64 padding",
            edit(&good, |v| {
                let i = lr_index(v, true);
                let d = padded(&v["prekeys"][i]["last_resort"]["replay_digest"]);
                v["prekeys"][i]["last_resort"]["replay_digest"] = json!(d);
            }),
        ),
        (
            "an inline replay record with base64 padding",
            edit(&good, |v| {
                let i = lr_index(v, true);
                let r = padded(&v["prekeys"][i]["last_resort"]["replay"]);
                v["prekeys"][i]["last_resort"]["replay"] = json!(r);
            }),
        ),
        (
            "no replay digest",
            edit(&good, |v| {
                let i = lr_index(v, true);
                v["prekeys"][i]["last_resort"]
                    .as_object_mut()
                    .unwrap()
                    .remove("replay_digest");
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

/// The stored unpadded base64 with `=` padding added: the same bytes to a
/// lenient decoder (checked), another spelling to the strict pickle.
fn padded(v: &Value) -> String {
    let s = v.as_str().unwrap();
    assert!(!s.is_empty() && !s.len().is_multiple_of(4), "{s}");
    let p = format!("{s}{}", "=".repeat(4 - s.len() % 4));
    assert_eq!(
        vodozemac::base64_decode(&p).unwrap(),
        vodozemac::base64_decode(s).unwrap()
    );
    p
}

#[test]
fn a_replay_count_that_does_not_match_the_inline_record_is_refused() {
    let (_, bob, _) = mid_life();
    let good = bob.store.pickle().to_json().unwrap();
    let id = bob.store.last_resort_ids()[0].clone();
    let bad = edit(&good, |v| {
        for p in v["prekeys"].as_array_mut().unwrap() {
            if p["key_id"] == json!(id) {
                p["last_resort"]["replay_len"] = json!(1);
            }
        }
    });
    assert_eq!(
        PrekeyStore::<pqolm::kem::DefaultKem>::from_pickle(
            PrekeyStorePickle::from_json(&bad).unwrap(),
            &bob.acct
        )
        .unwrap_err(),
        Error::Inconsistent("replay entries: count")
    );
}

#[test]
fn a_store_loaded_beside_another_account_is_refused_by_identity_key() {
    // Including a store with no reusable keys, whose fallback-key notes
    // would match any account that has none either.
    let (_, bob, _) = mid_life();
    let empty = Dev::new("@b:y", "B");
    for (store, owner) in [(&bob.store, &bob.acct), (&empty.store, &empty.acct)] {
        let json = store.pickle().to_json().unwrap();
        let load = |acct: &vodozemac::olm::Account| -> Result<PrekeyStore, Error> {
            PrekeyStore::from_pickle(PrekeyStorePickle::from_json(&json).unwrap(), acct)
        };
        assert!(load(owner).is_ok());
        let stranger = Dev::new("@b:y", "B");
        assert_eq!(
            load(&stranger.acct).unwrap_err(),
            Error::Inconsistent("identity key")
        );
        // The same through the device pickle.
        let mut device: Value =
            serde_json::from_str(&pickle_device(owner, store).to_json().unwrap()).unwrap();
        device["account"] = serde_json::to_value(stranger.acct.pickle()).unwrap();
        assert_eq!(
            unpickle_device::<pqolm::kem::DefaultKem>(
                DevicePickle::from_json(&device.to_string()).unwrap()
            )
            .map(|_| ()),
            Err(Error::Inconsistent("identity key"))
        );
    }
    // A store used beside another account refuses there too, changing nothing.
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, true, false);
    let mut stranger = Dev::new("@b:y", "B");
    assert_eq!(
        create_inbound(
            &stranger.acct,
            "@b:y",
            "B",
            &bob.store,
            &alice.verified(),
            &m,
            &id,
            &o.kem_ciphertext
        )
        .unwrap_err(),
        Error::Inconsistent("identity key")
    );
    assert_eq!(
        bob.store
            .rotate_reusable_keys(&mut stranger.acct, NOW)
            .unwrap_err(),
        Error::Inconsistent("identity key")
    );
    assert_eq!(
        bob.store
            .retire_after_restore(&mut stranger.acct, NOW)
            .unwrap_err(),
        Error::Inconsistent("identity key")
    );
    assert_eq!(
        bob.store
            .signed_prekey(&stranger.acct, "@b:y", "B", &id)
            .unwrap_err(),
        Error::Inconsistent("identity key")
    );
}

#[test]
fn fallback_keys_moved_behind_the_store_load_and_ask_for_retirement() {
    // Probe: the client library rotates its own fallback key. Loading must
    // not brick the device: it loads, says what to do, accepts and sends
    // meanwhile, and recovers with retire_after_restore.
    let (_, bob, _) = mid_life();
    let json = bob.store.pickle().to_json().unwrap();
    let load = |acct: &vodozemac::olm::Account| -> PrekeyStore {
        PrekeyStore::from_pickle(PrekeyStorePickle::from_json(&json).unwrap(), acct).unwrap()
    };
    assert!(!load(&bob.acct).needs_retirement());
    let mut moved = vodozemac::olm::Account::from_pickle(bob.acct.pickle());
    moved.generate_fallback_key();
    let mut forgot = vodozemac::olm::Account::from_pickle(bob.acct.pickle());
    forgot.forget_fallback_key();
    for acct in [&moved, &forgot] {
        let store = load(acct);
        assert!(store.needs_retirement());
        assert_eq!(
            store.rotation_due(NOW),
            Some(RotationReason::NeedsRetirement)
        );
        assert_eq!(
            store.check_consistency(acct).unwrap_err(),
            Error::Inconsistent("fallback keys")
        );
    }
    // The same through the device pickle.
    let mut device: Value =
        serde_json::from_str(&pickle_device(&bob.acct, &bob.store).to_json().unwrap()).unwrap();
    device["account"] = serde_json::to_value(forgot.pickle()).unwrap();
    let (_, store) = unpickle_device::<pqolm::kem::DefaultKem>(
        DevicePickle::from_json(&device.to_string()).unwrap(),
    )
    .unwrap();
    assert!(store.needs_retirement());
}

#[test]
fn the_whole_recovery_path_after_the_client_rotated_its_own_fallback_key() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let carol = Dev::new("@c:z", "C");
    // An exchange in flight to the old fallback key and last-resort prekey.
    let (o_old, m_old, id_old) = start(&alice, &mut bob, true, true);
    // The client library rotates the fallback key itself, twice (the old
    // key falls out of both slots), and publishes.
    bob.acct.generate_fallback_key();
    bob.acct.generate_fallback_key();
    let sdk_key = *bob.acct.fallback_key().values().next().unwrap();
    bob.acct.mark_keys_as_published();
    let before = state(&bob);
    assert_eq!(
        bob.store
            .rotate_reusable_keys(&mut bob.acct, NOW + 8 * 86_400)
            .unwrap_err(),
        Error::NeedsRetirement
    );
    assert_eq!(
        bob.store
            .erase_expired_reusable_keys(&mut bob.acct, NOW + 30 * 86_400)
            .unwrap_err(),
        Error::NeedsRetirement
    );
    assert_eq!(state(&bob), before, "both refusals changed nothing");
    // Saved and loaded in this state: it loads.
    let saved = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    let (acct, store) = unpickle_device(DevicePickle::from_json(&saved).unwrap()).unwrap();
    let mut bob = Dev {
        acct,
        store,
        user: "@b:y".into(),
        device: "B".into(),
    };
    assert_eq!(
        bob.store.rotation_due(NOW + 30 * 86_400),
        Some(RotationReason::NeedsRetirement)
    );

    // Meanwhile: the exchange to the key the client threw away is refused
    // (the account no longer holds it), spending nothing ...
    let held = spendable(&bob, &id_old);
    assert_eq!(
        accept(&alice, &mut bob, &m_old, &id_old, &o_old.kem_ciphertext).unwrap_err(),
        Error::UnknownOneTimeKey
    );
    assert_eq!(spendable(&bob, &id_old), held);
    // ... a new exchange to the client's own fallback key and the store's
    // last-resort prekey is accepted, FB read from the account ...
    let dev = bob.verified();
    let otk = CurveOneTimeKey::from_signed_json(
        &bob.sign(json!({ "key": sdk_key.to_base64(), "fallback": true }))
            .to_string(),
        &dev,
    )
    .unwrap();
    let (kid, obj, _) = bob.kem(true);
    let kem = KemPrekey::from_signed_json(&obj, &kid, &dev).unwrap();
    let mut o = create_outbound(&carol.acct, "@c:z", "C", &dev, &otk, &kem).unwrap();
    let m = first(&mut o, "meanwhile");
    let i = accept(&carol, &mut bob, &m, &kid, &o.kem_ciphertext).unwrap();
    assert_eq!(i.plaintext.as_slice(), b"meanwhile");
    assert!(i.record.one_time_fallback && i.record.kem_last_resort);
    // ... and sending works.
    let (mut out, _, _) = start(&bob, &mut Dev::new("@d:w", "D"), false, false);
    assert!(matches!(
        out.session.encrypt("x").unwrap(),
        OlmMessage::PreKey(_)
    ));

    // Recovery.
    let new = bob
        .store
        .retire_after_restore(&mut bob.acct, NOW + 30 * 86_400)
        .unwrap();
    assert_eq!(new.erased_kem_prekeys, vec![kid.clone()]);
    assert!(!bob.store.needs_retirement());
    bob.store.check_consistency(&bob.acct).unwrap();
    assert_eq!(
        fallback_keys(&bob.acct).unwrap(),
        FallbackKeys {
            current: Some(new.fallback_key),
            previous: None
        }
    );
    assert_eq!(bob.store.rotation_due(NOW + 30 * 86_400), None);
    // And ordinary rotation works again, through a reload.
    bob.acct.mark_keys_as_published();
    bob.store.mark_published().unwrap();
    let saved = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    let (mut acct, mut store): (_, PrekeyStore) =
        unpickle_device(DevicePickle::from_json(&saved).unwrap()).unwrap();
    assert!(!store.needs_retirement());
    store
        .rotate_reusable_keys(&mut acct, NOW + 40 * 86_400)
        .unwrap();
    store.check_consistency(&acct).unwrap();
}

#[test]
fn counters_and_times_out_of_range_are_refused_without_overflow() {
    // Probe: a pickle with the creation counter at u64::MAX used to load and
    // then overflow on the next prekey. Now it does not load; and a store at
    // the top of the range refuses the next change instead of wrapping.
    let mut bob = Dev::new("@b:y", "B");
    bob.store.generate_one_time_prekey(NOW).unwrap();
    let j = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    for (made, generation) in [(u64::MAX, 1), (1, u64::MAX)] {
        let bad = edit(&j, |v| {
            v["prekeys"]["made"] = json!(made);
            v["prekeys"]["generation"] = json!(generation);
        });
        assert_eq!(
            unpickle_device::<pqolm::kem::DefaultKem>(DevicePickle::from_json(&bad).unwrap())
                .map(|_| ())
                .unwrap_err(),
            Error::Malformed("prekey store pickle: counter")
        );
    }
    // The generation at the top: changes in memory still work (they do not
    // move it), and the write that would pass it is refused.
    let top = edit(&j, |v| v["prekeys"]["generation"] = json!(MAX_COUNTER));
    let (acct, mut store): (_, PrekeyStore) =
        unpickle_device(DevicePickle::from_json(&top).unwrap()).unwrap();
    store.generate_one_time_prekey(NOW).unwrap();
    assert_eq!(
        PreparedBatch::new(&acct, &store).unwrap_err(),
        Error::Exhausted
    );
    // The creation counter at the top: the next prekey is refused.
    {
        let top = edit(&j, |v| v["prekeys"]["made"] = json!(MAX_COUNTER));
        let (mut acct, mut store): (_, PrekeyStore) =
            unpickle_device(DevicePickle::from_json(&top).unwrap()).unwrap();
        let before = store.pickle().to_json().unwrap();
        assert_eq!(
            store.generate_one_time_prekey(NOW).unwrap_err(),
            Error::Exhausted
        );
        assert_eq!(
            store.rotate_reusable_keys(&mut acct, NOW).unwrap_err(),
            Error::Exhausted
        );
        assert_eq!(*store.pickle().to_json().unwrap(), *before);
        let fallback_before = fallback_keys(&acct).unwrap();
        assert_eq!(
            fallback_before,
            FallbackKeys::default(),
            "account untouched"
        );
    }
    // A time past year 9999 is refused by every call that takes one.
    let mut bob = Dev::new("@b:y", "B");
    let before = state(&bob);
    for now in [MAX_TIME + 1, u64::MAX] {
        assert_eq!(
            bob.store.generate_one_time_prekey(now).unwrap_err(),
            Error::TimeOutOfRange
        );
        assert_eq!(
            bob.store
                .rotate_reusable_keys(&mut bob.acct, now)
                .unwrap_err(),
            Error::TimeOutOfRange
        );
        assert_eq!(
            bob.store
                .retire_after_restore(&mut bob.acct, now)
                .unwrap_err(),
            Error::TimeOutOfRange
        );
        assert_eq!(
            bob.store
                .erase_expired_reusable_keys(&mut bob.acct, now)
                .unwrap_err(),
            Error::TimeOutOfRange
        );
    }
    assert_eq!(state(&bob), before);
    bob.store
        .rotate_reusable_keys(&mut bob.acct, MAX_TIME)
        .unwrap();
}

#[test]
fn a_rotation_with_the_clock_set_back_still_makes_a_loadable_pickle() {
    let mut bob = Dev::new("@b:y", "B");
    bob.store.rotate_reusable_keys(&mut bob.acct, NOW).unwrap();
    // The clock went back a day: the replaced pair is retired at its own
    // creation time, never before it.
    bob.store
        .rotate_reusable_keys(&mut bob.acct, NOW - 86_400)
        .unwrap();
    let j = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    let (_, store): (_, PrekeyStore) =
        unpickle_device(DevicePickle::from_json(&j).unwrap()).unwrap();
    assert_eq!(
        store.next_deadline(),
        Some(NOW - 86_400 + REUSABLE_MAX_AGE_SECS)
    );
}

#[test]
fn the_device_pickle_refuses_unknown_and_repeated_members_and_trailing_bytes() {
    let bob = Dev::new("@b:y", "B");
    let j = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    for (name, bad) in [
        (
            "unknown top-level member",
            edit(&j, |v| v["extra"] = json!(0)),
        ),
        (
            "unknown member in the store",
            edit(&j, |v| v["prekeys"]["extra"] = json!(0)),
        ),
        (
            "repeated member",
            j.replacen("{\"version\":1,", "{\"version\":1,\"version\":1,", 1),
        ),
        ("trailing bytes", format!("{} x", *j)),
    ] {
        assert_ne!(bad, *j, "{name}: the edit applied");
        assert!(
            matches!(DevicePickle::from_json(&bad), Err(Error::Malformed(_))),
            "{name}"
        );
    }
}

#[test]
fn unknown_members_inside_the_account_are_vodozemacs_and_are_skipped() {
    // The `account` member is vodozemac's AccountPickle, which does not
    // refuse unknown members. Recorded here as the behaviour: an unknown
    // member there loads and changes nothing about the account.
    let bob = Dev::new("@b:y", "B");
    let j = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    let extra = edit(&j, |v| v["account"]["bogus"] = json!(1));
    let (acct, store): (_, PrekeyStore) =
        unpickle_device(DevicePickle::from_json(&extra).unwrap()).unwrap();
    assert_eq!(*pickle_device(&acct, &store).to_json().unwrap(), *j);
    // vodozemac does refuse a member given twice, here through its alias
    // (`key_id` is an old name of `next_key_id`).
    let twice = edit(&j, |v| v["account"]["one_time_keys"]["key_id"] = json!(5));
    assert_eq!(
        DevicePickle::from_json(&twice).unwrap_err(),
        Error::Malformed("device pickle")
    );
}

#[test]
fn fallback_keys_read_the_pinned_account_pickle_layout() {
    // fallback_keys reads vodozemac 0.12.0's account pickle; this pins the
    // members it reads, so a vodozemac upgrade that moves them fails here.
    let mut acct = vodozemac::olm::Account::new();
    acct.generate_fallback_key();
    acct.mark_keys_as_published();
    acct.generate_fallback_key();
    let v = serde_json::to_value(acct.pickle()).unwrap();
    let f = &v["fallback_keys"];
    for slot in ["fallback_key", "previous_fallback_key"] {
        let key = f[slot]["key"].as_array().unwrap();
        assert_eq!(key.len(), 32, "{slot}");
        let secret: [u8; 32] = key
            .iter()
            .map(|b| b.as_u64().unwrap() as u8)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let public = vodozemac::Curve25519PublicKey::from(
            &vodozemac::Curve25519SecretKey::from_slice(&secret),
        );
        let read = fallback_keys(&acct).unwrap();
        let want = if slot == "fallback_key" {
            read.current
        } else {
            read.previous
        };
        assert_eq!(Some(public), want, "{slot}");
    }
    // And it agrees with what vodozemac's own API shows of the keys.
    assert_eq!(
        fallback_keys(&acct).unwrap().current,
        acct.fallback_key().values().next().copied()
    );
    // A layout this build does not know is refused, not guessed.
    let mut odd = v.clone();
    odd["fallback_keys"]["fallback_key"]["key"] = json!([1, 2, 3]);
    let odd: Result<vodozemac::olm::AccountPickle, _> = serde_json::from_value(odd);
    assert!(odd.is_err(), "vodozemac refuses it first");
}

#[test]
fn replay_records_can_be_kept_outside_the_pickle() {
    let (alice, mut bob, accepted) = mid_life();
    let full = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    let lean = pickle_device_without_replay(&bob.acct, &bob.store)
        .to_json()
        .unwrap();
    let rows = bob.store.replay_entries();
    assert_eq!(rows.len(), 3);
    let lean_v: Value = serde_json::from_str(&lean).unwrap();
    for p in lean_v["prekeys"]["prekeys"].as_array().unwrap() {
        if p["last_resort"].is_object() {
            assert!(p["last_resort"]["replay"].is_null());
            assert_eq!(
                p["last_resort"]["replay_len"],
                json!(bob.store.replay_record_len(p["key_id"].as_str().unwrap()))
            );
        }
    }
    // Loads with the rows, to the same store.
    let (acct, store): (_, PrekeyStore) =
        unpickle_device_with_replay(DevicePickle::from_json(&lean).unwrap(), rows.clone()).unwrap();
    assert_eq!(*pickle_device(&acct, &store).to_json().unwrap(), *full);
    // Without the rows, or with one missing, extra, repeated or misfiled: refused.
    assert!(matches!(
        unpickle_device::<pqolm::kem::DefaultKem>(DevicePickle::from_json(&lean).unwrap()),
        Err(Error::Malformed(_))
    ));
    let one_time = bob.store.unpublished_ids()[0].clone();
    let mut extra = rows.clone();
    extra.push(ReplayEntry {
        kem_key_id: rows[0].kem_key_id.clone(),
        tag: [7; 32],
    });
    let mut misfiled = rows.clone();
    misfiled[0].kem_key_id = one_time;
    let mut repeated = rows.clone();
    repeated.push(rows[0].clone());
    for (name, bad, want) in [
        (
            "one missing",
            rows[1..].to_vec(),
            Error::Inconsistent("replay entries: count"),
        ),
        (
            "one extra",
            extra,
            Error::Inconsistent("replay entries: count"),
        ),
        (
            "under a one-time prekey",
            misfiled,
            Error::Inconsistent("replay entries: count"),
        ),
        (
            "repeated",
            repeated,
            Error::Inconsistent("replay entries: repeated"),
        ),
    ] {
        assert_eq!(
            unpickle_device_with_replay::<pqolm::kem::DefaultKem>(
                DevicePickle::from_json(&lean).unwrap(),
                bad
            )
            .map(|_| ())
            .unwrap_err(),
            want,
            "{name}"
        );
    }
    // One row swapped for another value, the count unchanged: the digest
    // binds which rows, so this is refused (the reviewer's probe: before,
    // the swapped row loaded and the original message was accepted again).
    let mut swapped = rows.clone();
    swapped[0].tag = [7; 32];
    assert_eq!(
        unpickle_device_with_replay::<pqolm::kem::DefaultKem>(
            DevicePickle::from_json(&lean).unwrap(),
            swapped
        )
        .map(|_| ())
        .unwrap_err(),
        Error::Inconsistent("replay entries: digest")
    );
    // Rows under a prekey the pickle does not hold (left behind by a
    // rotation) are ignored and reported as rows to delete.
    let mut all = rows.clone();
    for tag in [[1; 32], [2; 32]] {
        all.push(ReplayEntry {
            kem_key_id: "gone".into(),
            tag,
        });
    }
    let (_, store): (_, PrekeyStore) =
        unpickle_device_with_replay(DevicePickle::from_json(&lean).unwrap(), all).unwrap();
    assert_eq!(store.replay_rows_to_delete(), ["gone".to_owned()]);
    assert_eq!(
        store.replay_entries(),
        rows,
        "the leftover rows are not loaded"
    );
    // A full pickle given rows as well is refused: one source only.
    assert!(matches!(
        unpickle_device_with_replay::<pqolm::kem::DefaultKem>(
            DevicePickle::from_json(&full).unwrap(),
            rows.clone()
        ),
        Err(Error::Malformed(_))
    ));

    // An accept writes one row and a lean pickle of bounded size.
    let (o, m, id) = start(&alice, &mut bob, true, false);
    let p = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    let row = p.changes().replay_entry.clone().unwrap();
    assert_eq!(row.kem_key_id, id);
    let lean_after = p
        .device_pickle_without_replay(&bob.acct, &bob.store)
        .unwrap()
        .to_json()
        .unwrap();
    let mut rows_after = rows.clone();
    rows_after.push(row);
    let (acct, store): (_, PrekeyStore) =
        unpickle_device_with_replay(DevicePickle::from_json(&lean_after).unwrap(), rows_after)
            .unwrap();
    let full_after = p
        .device_pickle(&bob.acct, &bob.store)
        .unwrap()
        .to_json()
        .unwrap();
    assert_eq!(
        *pickle_device(&acct, &store).to_json().unwrap(),
        *full_after
    );
    p.commit(&mut bob.acct, &mut bob.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert_eq!(
        *pickle_device(&bob.acct, &bob.store).to_json().unwrap(),
        *full_after
    );
    let _ = accepted;
}

/// Writes `bob`'s memory as it is (a batch with no exchange) and commits it;
/// returns the generation written.
fn write_all(bob: &mut Dev) -> u64 {
    let batch: PreparedBatch = PreparedBatch::new(&bob.acct, &bob.store).unwrap();
    assert!(batch.is_current(&bob.acct, &bob.store));
    let g = batch.generation();
    assert!(batch
        .commit(&mut bob.acct, &mut bob.store)
        .unwrap()
        .is_empty());
    g
}

#[test]
fn a_write_moves_the_generation_and_a_change_in_memory_does_not() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    assert_eq!(bob.store.generation(), 0, "nothing stored yet");
    assert!(!bob.store.has_unwritten_changes());
    // Each change is unwritten, leaves the generation alone, and makes an
    // earlier batch stale; the next write stores generation + 1 and clears it.
    let changed = |bob: &mut Dev, what: &str| {
        let g = bob.store.generation();
        assert!(bob.store.has_unwritten_changes(), "{what}");
        assert_eq!(write_all(bob), g + 1, "{what}");
        assert_eq!(bob.store.generation(), g + 1, "{what}");
        assert!(!bob.store.has_unwritten_changes(), "{what}");
    };
    let unchanged = |bob: &Dev, what: &str| {
        assert!(!bob.store.has_unwritten_changes(), "{what}");
    };
    let before: PreparedBatch = PreparedBatch::new(&bob.acct, &bob.store).unwrap();
    let (one, _) = bob.store.generate_one_time_prekey(NOW).unwrap();
    assert!(
        !before.is_current(&bob.acct, &bob.store),
        "a change makes it stale"
    );
    assert_eq!(
        bob.store.generation(),
        0,
        "a change in memory is not a write"
    );
    changed(&mut bob, "one-time prekey");
    bob.store.rotate_reusable_keys(&mut bob.acct, NOW).unwrap();
    changed(&mut bob, "rotation");
    bob.store.mark_published().unwrap();
    changed(&mut bob, "published");
    bob.store.mark_published().unwrap();
    unchanged(&bob, "nothing left to publish");
    bob.store.mark_reusable_keys_used().unwrap();
    changed(&mut bob, "used");
    bob.store.mark_reusable_keys_used().unwrap();
    unchanged(&bob, "already used");
    assert!(bob.store.remove_one_time_prekey(&one).unwrap());
    changed(&mut bob, "removed");
    assert!(!bob.store.remove_one_time_prekey(&one).unwrap());
    unchanged(&bob, "nothing removed");
    bob.store
        .rotate_reusable_keys(&mut bob.acct, NOW + 1)
        .unwrap();
    changed(&mut bob, "second rotation");
    assert_eq!(
        bob.store
            .erase_expired_reusable_keys(&mut bob.acct, NOW + 2)
            .unwrap(),
        None
    );
    unchanged(&bob, "nothing expired");
    bob.store
        .erase_expired_reusable_keys(&mut bob.acct, NOW + 1 + REUSABLE_GRACE_SECS)
        .unwrap()
        .unwrap();
    changed(&mut bob, "erased");
    bob.store.retire_after_restore(&mut bob.acct, NOW).unwrap();
    changed(&mut bob, "retired");
    bob.acct.mark_keys_as_published();
    bob.store.mark_published().unwrap();
    changed(&mut bob, "published");

    // An account change needs no report: a batch made before it is stale,
    // and the next write carries the account as it is in memory.
    let before: PreparedBatch = PreparedBatch::new(&bob.acct, &bob.store).unwrap();
    let new_key = bob.acct.generate_one_time_keys(1).created[0];
    assert!(!before.is_current(&bob.acct, &bob.store));
    let batch: PreparedBatch = PreparedBatch::new(&bob.acct, &bob.store).unwrap();
    let written = Account::from_pickle(batch.account_pickle(&bob.acct).unwrap());
    assert!(written.find_one_time_key(&new_key).is_some());
    let g = bob.store.generation();
    batch.commit(&mut bob.acct, &mut bob.store).unwrap();
    assert_eq!(bob.store.generation(), g + 1);

    // An accept is a write too.
    let (o, m, id) = start(&alice, &mut bob, false, false);
    write_all(&mut bob);
    let g0 = bob.store.generation();
    accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
    assert_eq!(bob.store.generation(), g0 + 1, "accept");
    // The generation is stored and read back.
    let j = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    let pickle = DevicePickle::from_json(&j).unwrap();
    assert_eq!(pickle.generation(), g0 + 1);
    let (_, store): (_, PrekeyStore) = unpickle_device(pickle).unwrap();
    assert_eq!(store.generation(), g0 + 1);
    assert!(!store.has_unwritten_changes());
}

// ---- the session record -----------------------------------------------------------------

#[test]
fn a_session_record_round_trips_and_its_session_resumes() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (mut o, m, id) = start(&alice, &mut bob, true, true);
    let p = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    // What the caller stores, as JSON text.
    let stored_record = serde_json::to_string(p.record()).unwrap();
    let stored_session = serde_json::to_string(&p.session_pickle()).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored_record).unwrap(),
        p.record().to_json(),
        "serde and to_json write the same form"
    );
    let record = p.record().clone();
    p.commit(&mut bob.acct, &mut bob.store)
        .map_err(|(e, _)| e)
        .unwrap();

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

// ---- mutated pickles (the reviewer's probe, kept) ---------------------------------------

fn leaf_paths(v: &Value, path: Vec<String>, out: &mut Vec<Vec<String>>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == "account" {
                    continue; // vodozemac's
                }
                let mut p = path.clone();
                p.push(k.clone());
                leaf_paths(x, p, out);
            }
        }
        Value::Array(a) if a.len() < 20 => {
            for (i, x) in a.iter().enumerate() {
                let mut p = path.clone();
                p.push(i.to_string());
                leaf_paths(x, p, out);
            }
        }
        _ => out.push(path),
    }
}

fn at_path<'a>(v: &'a mut Value, p: &[String]) -> &'a mut Value {
    p.iter()
        .fold(v, |v, k| match (k.parse::<usize>(), v.is_array()) {
            (Ok(i), true) => &mut v[i],
            _ => &mut v[k.as_str()],
        })
}

/// Every scalar of a mid-life device pickle (store side) replaced by each of
/// a set of awkward values: loading and then every operation either refuses
/// or works, and nothing panics.
#[test]
fn mutated_pickles_never_panic() {
    let (_, mut bob, _) = mid_life();
    bob.store.generate_one_time_prekey(NOW).unwrap();
    let base: Value =
        serde_json::from_str(&pickle_device(&bob.acct, &bob.store).to_json().unwrap()).unwrap();
    let mut paths = Vec::new();
    leaf_paths(&base, Vec::new(), &mut paths);
    let values = [
        json!(0),
        json!(1),
        json!(MAX_TIME),
        json!(MAX_TIME + 1),
        json!(MAX_COUNTER),
        json!(MAX_COUNTER + 1),
        json!(u64::MAX),
        json!(true),
        json!(null),
        json!(-1),
        json!("AAAA"),
        json!([]),
    ];
    let (mut tried, mut loaded) = (0, 0);
    for p in &paths {
        for v in &values {
            let mut j = base.clone();
            *at_path(&mut j, p) = v.clone();
            let s = j.to_string();
            tried += 1;
            let r = std::panic::catch_unwind(|| {
                let Ok(dp) = DevicePickle::from_json(&s) else {
                    return false;
                };
                let Ok((mut a, mut st)) = unpickle_device::<pqolm::kem::DefaultKem>(dp) else {
                    return false;
                };
                for now in [0, NOW, MAX_TIME] {
                    let _ = st.rotation_due(now);
                    let _ = st.next_deadline();
                    let _ = st.erase_expired_reusable_keys(&mut a, now);
                    let _ = st.generate_one_time_prekey(now);
                    let _ = st.mark_published();
                    let _ = st.mark_reusable_keys_used();
                    let _ = st.rotate_reusable_keys(&mut a, now);
                    let _ = st.retire_after_restore(&mut a, now);
                    let _ = st.check_consistency(&a);
                    if let Ok(b) = PreparedBatch::new(&a, &st) {
                        let _ = b.device_pickle(&a, &st).map(|p| p.to_json());
                        let _ = b.commit(&mut a, &mut st);
                    }
                }
                true
            });
            match r {
                Ok(true) => loaded += 1,
                Ok(false) => {}
                Err(_) => panic!("panic at {p:?} = {v}"),
            }
        }
    }
    assert!(tried > 500 && loaded > 0, "tried {tried}, loaded {loaded}");
}
