//! Hybrid rooms end to end, between machines of this build: room keys only
//! under the hybrid room algorithm, only over hybrid Olm sessions, only to
//! and from trusted devices; a device joining later, rotation when one
//! leaves, and stock-labelled events never decrypting. Feature on only.

use std::{collections::BTreeMap, iter};

use matrix_sdk_common::deserialized_responses::{UnableToDecryptReason, WithheldCode};
use matrix_sdk_crypto::{
    EncryptionSettings, RoomEventDecryptionResult, store::MemoryStore,
    types::events::room::encrypted::EncryptedEvent, types::requests::ToDeviceRequest,
};
use matrix_sdk_test::async_test;
use ruma::{
    OwnedDeviceId, UserId, api::client::to_device::send_event_to_device::v3::Response as ToDeviceResponse,
    serde::Raw,
};
use serde_json::{Value, json};

use crate::responder::{
    COMBINATIONS, Dev, carol_ids, claim, dave_ids, event, introduce, learn,
    pair, reads, room, room_message, sync, untrusted,
};

/// What `from`'s room key share for `users` sends: the encrypted events and
/// the withheld notices, by recipient device.
#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) keys: BTreeMap<OwnedDeviceId, Value>,
    pub(crate) withheld: BTreeMap<OwnedDeviceId, Value>,
}

pub(crate) async fn share_with(from: &Dev, users: &[&UserId]) -> Shared {
    let requests = from
        .machine
        .share_room_key(room(), users.iter().copied(), EncryptionSettings::default())
        .await
        .unwrap();
    let mut shared = Shared::default();
    for r in requests {
        let r: &ToDeviceRequest = &r;
        let kind = r.event_type.to_string();
        for devices in r.messages.values() {
            for (device, content) in devices {
                let ruma::to_device::DeviceIdOrAllDevices::DeviceId(device) = device else {
                    panic!("a room key for every device")
                };
                let content = content.json().get();
                match kind.as_str() {
                    "m.room.encrypted" => shared.keys.insert(device.clone(), event(from, content)),
                    "m.room_key.withheld" => {
                        shared.withheld.insert(device.clone(), serde_json::from_str(content).unwrap())
                    }
                    other => panic!("unexpected {other}"),
                };
            }
        }
        from.machine
            .mark_request_as_sent(&r.txn_id, &ToDeviceResponse::new())
            .await
            .unwrap();
    }
    shared
}

/// The session id a room event names.
pub(crate) fn session_of(message: &Raw<EncryptedEvent>) -> String {
    let event: Value = message.deserialize_as_unchecked().unwrap();
    event["content"]["session_id"].as_str().unwrap().to_owned()
}

fn algorithm_of(message: &Raw<EncryptedEvent>) -> String {
    let event: Value = message.deserialize_as_unchecked().unwrap();
    event["content"]["algorithm"].as_str().unwrap().to_owned()
}

/// `message` with its content under the stock room algorithm's name.
fn as_stock(message: &Raw<EncryptedEvent>) -> Raw<EncryptedEvent> {
    let mut event: Value = message.deserialize_as_unchecked().unwrap();
    event["content"]["algorithm"] = "m.megolm.v1.aes-sha2".into();
    serde_json::from_value(event).unwrap()
}

#[async_test]
async fn test_two_machines_talk_in_a_hybrid_room_in_all_four_flag_combinations() {
    for (n, combination) in COMBINATIONS.into_iter().enumerate() {
        let (alice, bob) = pair(MemoryStore::new(), combination, n).await;
        claim(&bob, &alice, combination, n).await;
        for (from, to) in [(&alice, &bob), (&bob, &alice)] {
            let shared = share_with(from, &[to.ids.0]).await;
            assert!(shared.withheld.is_empty(), "{combination:?}");
            let key = &shared.keys[to.ids.1];
            assert_eq!(key["content"]["algorithm"], pqolm::ALGORITHM);
            assert_eq!(sync(&to.machine, &[key.clone()]).await, ["m.room_key"]);

            let body = format!("{combination:?} from {}", from.ids.0);
            let message = room_message(from, &body).await;
            assert_eq!(algorithm_of(&message), pqolm::ROOM_ALGORITHM);
            assert!(reads(&to.machine, &message, &body).await, "{combination:?}");
            // Its session records that its key came over hybrid Olm.
            let session = to
                .machine
                .store()
                .get_inbound_group_session(room(), &session_of(&message))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(session.algorithm().as_str(), pqolm::ROOM_ALGORITHM);
            // Its encryption information is there, for a hybrid event only.
            assert!(to.machine.get_room_event_encryption_info(&message, room()).await.is_ok());
            let stock = as_stock(&message);
            assert!(to.machine.get_room_event_encryption_info(&stock, room()).await.is_err());
        }
    }
}

#[async_test]
async fn test_a_stock_labelled_event_never_decrypts_even_with_its_hybrid_room_key() {
    let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
    let shared = share_with(&alice, &[bob.ids.0]).await;
    sync(&bob.machine, &[shared.keys[bob.ids.1].clone()]).await;
    let message = room_message(&alice, "hybrid").await;
    assert!(reads(&bob.machine, &message, "hybrid").await);

    let stock = as_stock(&message);
    let result = bob.machine.try_decrypt_room_event(&stock, room(), &untrusted()).await.unwrap();
    assert!(matches!(result, RoomEventDecryptionResult::UnableToDecrypt(_)));
    assert!(bob.machine.decrypt_room_event(&stock, room(), &untrusted()).await.is_err());
    assert!(!bob.machine.is_room_key_available(&stock, room()).await.unwrap());
    // The sender cannot read it either.
    let result = alice.machine.try_decrypt_room_event(&stock, room(), &untrusted()).await.unwrap();
    assert!(matches!(result, RoomEventDecryptionResult::UnableToDecrypt(_)));
}

#[async_test]
async fn test_a_device_joining_later_gets_the_key_and_one_leaving_rotates_it() {
    let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
    let shared = share_with(&alice, &[bob.ids.0]).await;
    sync(&bob.machine, &[shared.keys[bob.ids.1].clone()]).await;
    let before = room_message(&alice, "before").await;

    // Carol joins: the same session reaches her, from where it stands.
    let carol = Dev::new(carol_ids()).await;
    introduce(&alice, &carol).await;
    learn(&carol.machine, &bob).await;
    claim(&alice, &carol, (true, true), 0).await;
    let shared = share_with(&alice, &[bob.ids.0, carol.ids.0]).await;
    assert_eq!(shared.keys.keys().collect::<Vec<_>>(), [carol.ids.1], "Bob has it already");
    assert_eq!(sync(&carol.machine, &[shared.keys[carol.ids.1].clone()]).await, ["m.room_key"]);
    let during = room_message(&alice, "during").await;
    assert_eq!(session_of(&during), session_of(&before), "a join does not rotate");
    assert!(reads(&carol.machine, &during, "during").await);
    assert!(reads(&bob.machine, &during, "during").await);
    assert!(!reads(&carol.machine, &before, "before").await, "nothing from before she joined");

    // Carol leaves: a new session, which she never gets.
    let shared = share_with(&alice, &[bob.ids.0]).await;
    assert_eq!(shared.keys.keys().collect::<Vec<_>>(), [bob.ids.1]);
    assert_eq!(sync(&bob.machine, &[shared.keys[bob.ids.1].clone()]).await, ["m.room_key"]);
    let after = room_message(&alice, "after").await;
    assert_ne!(session_of(&after), session_of(&during), "a leave rotates");
    assert_eq!(algorithm_of(&after), pqolm::ROOM_ALGORITHM);
    assert!(reads(&bob.machine, &after, "after").await);
    assert!(!reads(&carol.machine, &after, "after").await);
}

#[async_test]
async fn test_a_device_not_signed_by_its_owner_gets_nothing_and_is_not_heard() {
    let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
    // Dave's device, known without his cross-signing identity.
    let dave = Dev::new(dave_ids()).await;
    let unsigned = json!({
        "device_keys": { dave.ids.0: { dave.ids.1: dave.upload["device_keys"] } }
    });
    crate::trust::learn(&alice.machine, &unsigned).await;
    crate::trust::learn(&bob.machine, &unsigned).await;
    learn(&dave.machine, &alice).await;
    learn(&dave.machine, &bob).await;
    // No claim for it.
    let missing = alice.machine.get_missing_sessions(iter::once(dave.ids.0)).await.unwrap();
    assert!(missing.is_none(), "no claim for an untrusted device");

    // A room key share: Bob's, and a notice for Dave, under the hybrid name.
    let shared = share_with(&alice, &[bob.ids.0, dave.ids.0]).await;
    assert_eq!(shared.keys.keys().collect::<Vec<_>>(), [bob.ids.1]);
    let notice = &shared.withheld[dave.ids.1];
    assert_eq!(notice["code"], "m.unverified");
    assert_eq!(notice["algorithm"], pqolm::ROOM_ALGORITHM);
    // Dave reads the notice: his undecryptable event says why.
    let notice = json!({ "sender": alice.ids.0, "type": "m.room_key.withheld", "content": notice });
    sync(&dave.machine, &[notice]).await;
    let message = room_message(&alice, "x").await;
    assert!(!reads(&dave.machine, &message, "x").await);
    let result = dave.machine.try_decrypt_room_event(&message, room(), &untrusted()).await;
    let RoomEventDecryptionResult::UnableToDecrypt(info) = result.unwrap() else {
        panic!("decrypted")
    };
    let unverified = Some(WithheldCode::Unverified);
    assert!(
        matches!(info.reason, UnableToDecryptReason::MissingMegolmSession { ref withheld_code } if *withheld_code == unverified),
        "{info:?}"
    );

    // What Dave sends is held, not taken: he trusts Alice, she does not
    // trust him (it goes, undecryptable, after the hold's 60 seconds).
    claim(&dave, &alice, (false, false), 1).await;
    let shared = share_with(&dave, &[alice.ids.0]).await;
    let key = shared.keys[alice.ids.1].clone();
    assert!(sync(&alice.machine, &[key]).await.is_empty(), "held");
    assert!(sync(&alice.machine, &[]).await.is_empty(), "while untrusted");
    assert!(!reads(&alice.machine, &room_message(&dave, "y").await, "y").await);
}

#[async_test]
async fn test_a_new_device_of_a_member_gets_the_key_from_where_it_stands() {
    let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
    let shared = share_with(&alice, &[bob.ids.0]).await;
    sync(&bob.machine, &[shared.keys[bob.ids.1].clone()]).await;
    let before = room_message(&alice, "before").await;

    // Bob's second device, signed by his identity: the same session reaches
    // it, from where it stands.
    let bob2 = bob.own((bob.ids.0, ruma::device_id!("BOB2")), MemoryStore::new()).await;
    learn(&bob2.machine, &alice).await;
    crate::trust::learn(&alice.machine, &bob2.answer).await;
    claim(&alice, &bob2, (true, true), 0).await;
    let shared = share_with(&alice, &[bob.ids.0]).await;
    assert_eq!(shared.keys.keys().collect::<Vec<_>>(), [bob2.ids.1], "Bob's first has it");
    let key = shared.keys[bob2.ids.1].clone();
    assert_eq!(sync(&bob2.machine, &[key]).await, ["m.room_key"]);
    let during = room_message(&alice, "during").await;
    assert_eq!(session_of(&during), session_of(&before), "a new device does not rotate");
    assert!(reads(&bob2.machine, &during, "during").await);
    assert!(reads(&bob.machine, &during, "during").await);
    assert!(!reads(&bob2.machine, &before, "before").await, "nothing from before it came");
}
