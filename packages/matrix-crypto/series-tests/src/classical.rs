//! A stock peer, shut out (SPEC 12: no classical Olm). Inverted by S3.6 from
//! "a stock peer still gets a classical claim": with the feature on, a
//! device that does not list the hybrid session algorithm is a device
//! without Olm, even when its owner's identity signs it. It gets no claim,
//! no session, no to-device event and no room key (a `m.no_olm` notice
//! under the hybrid room name), and a classical message from it is refused
//! before any session is looked up. Feature on only.

use std::{collections::BTreeMap, iter, sync::Arc};

use matrix_sdk_crypto::{
    CollectStrategy, DeviceData, EncryptionSettings, OlmError, OlmMachine, OlmMachineBuilder,
    store::{
        CryptoStore, MemoryStore,
        types::{Changes, DeviceChanges},
    },
    types::{
        DeviceKey, DeviceKeys, EventEncryptionAlgorithm, Signatures, requests::AnyOutgoingRequest,
    },
};
use matrix_sdk_test::async_test;
use ruma::{
    DeviceKeyAlgorithm, DeviceKeyId, OneTimeKeyAlgorithm, RoomId, UserId,
    canonical_json::to_canonical_value, device_id, room_id, user_id,
};
use serde_json::{Value, json};
use vodozemac::olm::{OlmMessage, SessionConfig};

use crate::trust;

fn bob() -> &'static UserId {
    user_id!("@bob:localhost")
}

fn room() -> &'static RoomId {
    room_id!("!stock:localhost")
}

/// The keys of a device that lists the stock algorithms, as a stock client
/// publishes them, for `account`.
fn stock_keys(account: &vodozemac::olm::Account) -> DeviceKeys {
    let device = device_id!("STOCK");
    let keys = BTreeMap::from([
        (
            DeviceKeyId::from_parts(DeviceKeyAlgorithm::Curve25519, device),
            DeviceKey::Curve25519(account.curve25519_key()),
        ),
        (
            DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, device),
            DeviceKey::Ed25519(account.ed25519_key()),
        ),
    ]);
    let algorithms = vec![
        EventEncryptionAlgorithm::OlmV1Curve25519AesSha2,
        EventEncryptionAlgorithm::MegolmV1AesSha2,
    ];
    let mut keys =
        DeviceKeys::new(bob().to_owned(), device.to_owned(), algorithms, keys, Signatures::new());
    // Signed as Matrix signs JSON: without `signatures` and `unsigned`.
    let mut signed = serde_json::to_value(&keys).unwrap();
    signed.as_object_mut().unwrap().retain(|k, _| k != "signatures" && k != "unsigned");
    let canonical = to_canonical_value(signed).unwrap().to_string();
    keys.signatures.add_signature(
        bob().to_owned(),
        DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, device),
        account.sign(&canonical),
    );
    keys
}

/// Alice's machine, with a verified identity of her own, that knows Bob's
/// identity and his stock device, which his identity signs: trusted by
/// SPEC 1, so what it does not get is for want of the hybrid algorithm.
async fn alice_knowing_a_trusted_stock_device(
    stock: &vodozemac::olm::Account,
) -> (OlmMachine, Arc<MemoryStore>) {
    let bob_machine = OlmMachine::new(bob(), device_id!("BOB")).await;
    let bob_answer = trust::cross_sign(&bob_machine).await;
    let changes = Changes {
        devices: DeviceChanges {
            new: vec![DeviceData::try_from(&stock_keys(stock)).unwrap()],
            ..Default::default()
        },
        ..Default::default()
    };
    bob_machine.store().save_changes(changes).await.unwrap();
    let bob_answer = trust::sign_own(&bob_machine, &bob_answer, device_id!("STOCK")).await;

    let store = Arc::new(MemoryStore::new());
    let alice = OlmMachineBuilder::new(user_id!("@alice:localhost"), device_id!("ALICE"))
        .with_crypto_store(store.clone())
        .build()
        .await
        .unwrap();
    trust::cross_sign(&alice).await;
    trust::learn(&alice, &bob_answer).await;
    let device = alice.get_device(bob(), device_id!("STOCK"), None).await.unwrap().unwrap();
    assert!(device.is_cross_signed_by_owner(), "trusted");
    (alice, store)
}

#[async_test]
async fn test_a_stock_peer_gets_no_claim_no_session_and_no_room_key() {
    let stock = vodozemac::olm::Account::new();
    let (alice, _) = alice_knowing_a_trusted_stock_device(&stock).await;
    let device = alice.get_device(bob(), device_id!("STOCK"), None).await.unwrap().unwrap();
    assert!(!device.supports_olm(), "a device without the hybrid algorithm has no Olm");

    // No claim of either kind; Bob's hybrid device is claimed as usual.
    let (_, claim) = alice.get_missing_sessions(iter::once(bob())).await.unwrap().unwrap();
    assert_eq!(claim.one_time_keys[bob()].keys().collect::<Vec<_>>(), [device_id!("BOB")]);
    let requests = alice.outgoing_requests().await.unwrap();
    for r in &requests {
        if let AnyOutgoingRequest::KeysClaim(c) = r.request() {
            assert!(!c.one_time_keys[bob()].contains_key(device_id!("STOCK")));
        }
    }
    assert_eq!(
        claim.one_time_keys[bob()][device_id!("BOB")],
        OneTimeKeyAlgorithm::SignedCurve25519
    );

    // No to-device event, whatever the caller asks.
    for strategy in [CollectStrategy::AllDevices, CollectStrategy::IdentityBasedStrategy] {
        let raw = device.encrypt_event_raw("org.example.test", &json!({}), strategy).await;
        assert!(matches!(raw, Err(OlmError::MissingSession)), "{raw:?}");
    }

    // A room key share: a `m.no_olm` notice for it, under the hybrid name,
    // and no room key.
    let requests = alice
        .share_room_key(room(), iter::once(bob()), EncryptionSettings::default())
        .await
        .unwrap();
    let mut notices = vec![];
    for r in &requests {
        let to_stock = r.messages.get(bob()).and_then(|m| {
            m.iter().find(|(d, _)| d.to_string() == "STOCK").map(|(_, c)| c.json().get().to_owned())
        });
        if let Some(content) = to_stock {
            assert_eq!(r.event_type.to_string(), "m.room_key.withheld", "no room key");
            notices.push(serde_json::from_str::<Value>(&content).unwrap());
        }
    }
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["code"], "m.no_olm");
    assert_eq!(notices[0]["algorithm"], pqolm::ROOM_ALGORITHM);
}

/// A classical message from the stock peer, normal or pre-key: refused
/// before any session is looked up. Alice's store holds a classical session
/// that would decrypt the normal one (made before the feature was on); it is
/// left exactly as it was, and no session is made from the pre-key one.
#[async_test]
async fn test_a_classical_message_is_refused_before_any_session_is_looked_up() {
    let mut stock = vodozemac::olm::Account::new();
    let (alice, store) = alice_knowing_a_trusted_stock_device(&stock).await;
    stock.generate_one_time_keys(1);
    let otk = *stock.one_time_keys().values().next().unwrap();
    stock.mark_keys_as_published();

    // The stored classical session, and the stock peer's side of it.
    let account = store.load_account().await.unwrap().unwrap();
    let session = account
        .create_outbound_session_helper(
            SessionConfig::version_1(),
            stock.curve25519_key(),
            otk,
            false,
            account.device_keys(),
        )
        .unwrap();
    let first = session.inner.lock().await.encrypt("first").unwrap();
    let OlmMessage::PreKey(first) = first else { panic!("a pre-key message") };
    let mut theirs = stock
        .create_inbound_session(SessionConfig::version_1(), account.identity_keys().curve25519, &first)
        .unwrap()
        .session;
    store.save_changes(Changes { sessions: vec![session.clone()], ..Default::default() }).await.unwrap();
    let before = serde_json::to_string(&session.pickle().await).unwrap();
    let ours = account.identity_keys().curve25519.to_base64();
    let stock_key = stock.curve25519_key().to_base64();

    // A pre-key message from a second stock session, on one of the
    // Curve25519 one-time keys Alice still uploads.
    let requests = alice.outgoing_requests().await.unwrap();
    let upload = requests
        .iter()
        .find_map(|r| match r.request() {
            AnyOutgoingRequest::KeysUpload(u) => Some(u.one_time_keys.clone()),
            _ => None,
        })
        .unwrap();
    let (id, key) = upload.iter().next().unwrap();
    assert!(id.as_str().starts_with("signed_curve25519:"));
    let key: Value = key.deserialize_as_unchecked().unwrap();
    let key = vodozemac::Curve25519PublicKey::from_base64(key["key"].as_str().unwrap()).unwrap();
    let other = vodozemac::olm::Account::new();
    let mut from_other = other
        .create_outbound_session(SessionConfig::version_1(), account.identity_keys().curve25519, key)
        .unwrap();
    let pre_key = from_other.encrypt("pre-key").unwrap();
    let other_key = other.curve25519_key().to_base64();

    let normal = theirs.encrypt("normal").unwrap();
    for event in [classical(&stock_key, &ours, &normal), classical(&other_key, &ours, &pre_key)] {
        let lists = ruma::api::client::sync::sync_events::DeviceLists::new();
        let changes = matrix_sdk_crypto::EncryptionSyncChanges {
            to_device_events: vec![serde_json::from_value(event).unwrap()],
            changed_devices: &lists,
            one_time_keys_counts: &BTreeMap::new(),
            unused_fallback_keys: None,
            next_batch_token: None,
        };
        let settings = matrix_sdk_crypto::DecryptionSettings {
            sender_device_trust_requirement: matrix_sdk_crypto::TrustRequirement::Untrusted,
        };
        let (events, _) = alice.receive_sync_changes(changes, &settings).await.unwrap();
        assert!(matches!(
            events.as_slice(),
            [matrix_sdk_common::deserialized_responses::ProcessedToDeviceEvent::UnableToDecrypt { .. }]
        ));
    }
    let stored = store.get_sessions(&stock_key).await.unwrap().unwrap();
    assert_eq!(stored.len(), 1, "no session from the pre-key message");
    assert_eq!(serde_json::to_string(&stored[0].pickle().await).unwrap(), before, "untouched");
    assert!(store.get_sessions(&other_key).await.unwrap().is_none());
}

/// A classical `m.room.encrypted` to-device event carrying `message`.
fn classical(sender_key: &str, recipient_key: &str, message: &OlmMessage) -> Value {
    let (message_type, body) = message.clone().to_parts();
    json!({
        "sender": bob(),
        "type": "m.room.encrypted",
        "content": {
            "algorithm": "m.olm.v1.curve25519-aes-sha2",
            "sender_key": sender_key,
            "ciphertext": { recipient_key: { "type": message_type, "body": vodozemac::base64_encode(body) } },
        }
    })
}

/// A peer that lists only the hybrid algorithm, signed by its owner's
/// identity, gets a Curve25519 key claim from `get_missing_sessions` and an
/// ML-KEM prekey claim among the outgoing requests; one its owner's identity
/// does not sign gets neither (SPEC 1).
#[async_test]
async fn test_a_hybrid_peer_gets_a_claim_of_each_kind_only_when_trusted() {
    for signed in [true, false] {
        let bob_machine = OlmMachine::new(bob(), device_id!("HYBRID")).await;
        let answer = trust::cross_sign(&bob_machine).await;
        let answer = if signed {
            answer
        } else {
            let device = bob_machine.get_device(bob(), device_id!("HYBRID"), None).await;
            let mut keys = serde_json::to_value(device.unwrap().unwrap().as_device_keys()).unwrap();
            keys["signatures"].as_object_mut().unwrap()[bob().as_str()]
                .as_object_mut()
                .unwrap()
                .retain(|id, _| id == "ed25519:HYBRID");
            json!({ "device_keys": { bob(): { "HYBRID": keys } } })
        };
        let alice = OlmMachine::new(user_id!("@alice:localhost"), device_id!("ALICE")).await;
        trust::learn(&alice, &answer).await;
        let claim = alice.get_missing_sessions(iter::once(bob())).await.unwrap();
        let second: Vec<_> = alice
            .outgoing_requests()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|r| match r.request() {
                AnyOutgoingRequest::KeysClaim(c) => {
                    Some(c.one_time_keys[bob()][device_id!("HYBRID")].clone())
                }
                _ => None,
            })
            .collect();
        if signed {
            let (_, claim) = claim.expect("a first claim for the hybrid peer");
            assert_eq!(
                claim.one_time_keys[bob()][device_id!("HYBRID")],
                OneTimeKeyAlgorithm::SignedCurve25519
            );
            assert_eq!(second, [OneTimeKeyAlgorithm::from(pqolm::KEM_KEY_ALGORITHM)]);
        } else {
            assert!(claim.is_none(), "no claim for an untrusted device");
            assert!(second.is_empty());
        }
    }
}
