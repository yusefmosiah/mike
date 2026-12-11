//! The facilities SPEC 12 rules out, or the series refuses by decision,
//! each refused through the public API with a typed error or the
//! facility-unavailable outcome, never a panic: key backup and its key,
//! room key imports and exports, secrets bundles, and history bundles
//! (MSC4268). Forwarded room keys and key requests are in `responder`,
//! dehydrated devices in `dehydration`. Feature on only.

use std::iter;

use matrix_sdk_crypto::{
    EncryptionSettings, OlmMachine, RoomEventDecryptionResult, olm::SenderData,
    store::types::{BackupDecryptionKey, StoredRoomKeyBundleData},
    types::{
        SecretsBundle,
        events::{room::encrypted::EncryptedEvent, room_key_bundle::RoomKeyBundleContent},
        room_history::RoomKeyBundle,
        requests::AnyOutgoingRequest,
    },
};
use matrix_sdk_test::async_test;
use ruma::{
    MilliSecondsSinceUnixEpoch, RoomId, device_id,
    events::{
        AnyMessageLikeEventContent,
        room::{
            EncryptedFile, EncryptedFileHashes, V2EncryptedFileInfo,
            message::RoomMessageEventContent,
        },
        secret::request::SecretName,
    },
    owned_mxc_uri, room_id,
    serde::Raw,
    user_id,
};
use serde_json::{Value, json};

use crate::{
    responder::{Dev, alice_ids, claim, send, sync},
    trust,
};

fn room() -> &'static RoomId {
    room_id!("!refusals:localhost")
}

/// A machine with a verified identity, holding its room's session, and one
/// event it encrypted in that room.
async fn sender() -> (OlmMachine, Raw<EncryptedEvent>) {
    let alice = OlmMachine::new(user_id!("@alice:localhost"), device_id!("ALICE")).await;
    trust::cross_sign(&alice).await;
    alice
        .share_room_key(room(), iter::empty(), EncryptionSettings::default())
        .await
        .unwrap();
    let content =
        AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent::text_plain("history"));
    let encrypted = alice.encrypt_room_event(room(), content).await.unwrap();
    let event = json!({
        "event_id": "$history:localhost",
        "origin_server_ts": MilliSecondsSinceUnixEpoch::now(),
        "sender": alice.user_id(),
        "type": "m.room.encrypted",
        "content": encrypted.content.deserialize_as_unchecked::<Value>().unwrap(),
    });
    (alice, serde_json::from_value(event).unwrap())
}

async fn reads(machine: &OlmMachine, event: &Raw<EncryptedEvent>) -> bool {
    let settings = matrix_sdk_crypto::DecryptionSettings {
        sender_device_trust_requirement: matrix_sdk_crypto::TrustRequirement::Untrusted,
    };
    let result = machine.try_decrypt_room_event(event, room(), &settings).await.unwrap();
    matches!(result, RoomEventDecryptionResult::Decrypted(_))
}

/// The room key `event` needs, exported by `machine` (outside the store's
/// export, which is refused), under each room algorithm's name.
async fn exported(machine: &OlmMachine, event: &Raw<EncryptedEvent>) -> Vec<Value> {
    let content: Value = event.deserialize_as_unchecked().unwrap();
    let session_id = content["content"]["session_id"].as_str().unwrap();
    let session = machine
        .store()
        .get_inbound_group_session(room(), session_id)
        .await
        .unwrap()
        .unwrap();
    let hybrid = serde_json::to_value(session.export().await).unwrap();
    assert_eq!(hybrid["algorithm"], pqolm::ROOM_ALGORITHM);
    let mut stock = hybrid.clone();
    stock["algorithm"] = "m.megolm.v1.aes-sha2".into();
    vec![hybrid, stock]
}

#[async_test]
async fn test_a_backup_is_never_enabled_and_its_key_never_kept() {
    let (alice, _) = sender().await;
    let backups = alice.backup_machine();
    let key = BackupDecryptionKey::new();
    backups.enable_backup_v1(key.megolm_v1_public_key()).await.unwrap();
    assert!(!backups.enabled().await, "not enabled");
    assert!(backups.backup().await.unwrap().is_none(), "nothing to back up");
    backups.save_decryption_key(Some(key), Some("1".to_owned())).await.unwrap();
    let keys = backups.get_backup_keys().await.unwrap();
    assert!(keys.decryption_key.is_none(), "its key is not kept");
    let secret = alice.store().export_secret(&SecretName::RecoveryKey).await.unwrap();
    assert!(secret.is_none(), "nor given out as a secret");
}

#[async_test]
async fn test_the_backup_key_is_never_asked_of_our_other_devices() {
    let first = Dev::new(alice_ids()).await;
    let second =
        first.own((alice_ids().0, device_id!("ALICE2")), matrix_sdk_crypto::store::MemoryStore::new()).await;
    assert!(second.machine.query_missing_secrets_from_other_sessions().await.unwrap());
    let mut names = vec![];
    for request in second.machine.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::ToDeviceRequest(r) = request.request() {
            for content in r.messages.values().flat_map(|m| m.values()) {
                let content: Value = serde_json::from_str(content.json().get()).unwrap();
                if let Some(name) = content["name"].as_str() {
                    names.push(name.to_owned());
                }
            }
        }
    }
    assert!(!names.is_empty(), "the cross-signing keys are asked for");
    assert!(!names.iter().any(|n| n == "m.megolm_backup.v1"), "{names:?}");
}

/// A backup key pushed (MSC4385, which both bindings build) by our own
/// verified device over a hybrid session is dropped; another pushed secret
/// still arrives, as an `m.secret.send` would.
#[async_test]
async fn test_a_pushed_backup_key_is_dropped() {
    let first = Dev::new(alice_ids()).await;
    let second =
        first.own((alice_ids().0, device_id!("ALICE2")), matrix_sdk_crypto::store::MemoryStore::new()).await;
    claim(&first, &second, (false, false), 0).await;
    let push = "io.element.msc4385.secret.push";
    for name in [SecretName::RecoveryKey, SecretName::CrossSigningSelfSigningKey] {
        let content = json!({ "name": name, "secret": "c2VjcmV0" });
        let event = send(&first, &second, push, content).await;
        assert_eq!(event["content"]["algorithm"], pqolm::ALGORITHM);
        assert_eq!(sync(&second.machine, &[event]).await, [push]);
    }
    let inbox = |name| second.machine.store().get_secrets_from_inbox(name);
    assert!(inbox(&SecretName::RecoveryKey).await.unwrap().is_empty(), "dropped");
    assert_eq!(inbox(&SecretName::CrossSigningSelfSigningKey).await.unwrap().len(), 1);
    let keys = second.machine.backup_machine().get_backup_keys().await.unwrap();
    assert!(keys.decryption_key.is_none());
}

#[async_test]
async fn test_room_keys_are_neither_exported_nor_imported() {
    let (alice, event) = sender().await;
    assert!(alice.store().export_room_keys(|_| true).await.unwrap().is_empty());

    let bob = OlmMachine::new(user_id!("@bob:localhost"), device_id!("BOB")).await;
    for key in exported(&alice, &event).await {
        let key = serde_json::from_value(key).unwrap();
        let result = bob.store().import_exported_room_keys(vec![key], |_, _| {}).await.unwrap();
        assert_eq!(result.imported_count, 0);
        assert!(!reads(&bob, &event).await);
    }
}

#[async_test]
async fn test_no_secrets_bundle_is_exported_or_imported() {
    let (alice, _) = sender().await;
    assert!(alice.store().export_secrets_bundle().await.is_err());
    let keys = alice.export_cross_signing_keys().await.unwrap().unwrap();
    let bundle: SecretsBundle = serde_json::from_value(json!({
        "cross_signing": {
            "master_key": keys.master_key,
            "self_signing_key": keys.self_signing_key,
            "user_signing_key": keys.user_signing_key,
        },
        "backup": null,
    }))
    .unwrap();
    let other = OlmMachine::new(alice.user_id(), device_id!("OTHER")).await;
    assert!(other.store().import_secrets_bundle(&bundle).await.is_err());
    let status = other.cross_signing_status().await;
    assert!(!status.has_master && !status.has_self_signing && !status.has_user_signing);
}

#[async_test]
async fn test_no_history_bundle_is_built_or_taken() {
    let (alice, event) = sender().await;
    let bundle = alice.store().build_room_key_bundle(room()).await.unwrap();
    assert!(bundle.room_keys.is_empty(), "no room key in it");
    let withheld = serde_json::to_value(&bundle.withheld).unwrap();
    assert!(!withheld.as_array().unwrap().is_empty());
    for notice in withheld.as_array().unwrap() {
        assert_eq!(notice["code"], "m.history_not_shared");
    }

    // A bundle from elsewhere that carries the key: not taken.
    let bob = OlmMachine::new(user_id!("@bob:localhost"), device_id!("BOB")).await;
    for key in exported(&alice, &event).await {
        let bundle: RoomKeyBundle =
            serde_json::from_value(json!({ "room_keys": [key], "withheld": [] })).unwrap();
        let info = StoredRoomKeyBundleData {
            sender_user: alice.user_id().to_owned(),
            sender_key: alice.identity_keys().curve25519,
            sender_data: SenderData::sender_verified(
                alice.user_id(),
                alice.device_id(),
                alice.identity_keys().ed25519,
            ),
            bundle_data: RoomKeyBundleContent {
                room_id: room().to_owned(),
                file: EncryptedFile::new(
                    owned_mxc_uri!("mxc://example.com/0"),
                    V2EncryptedFileInfo::encode([0; 32], [0; 16]).into(),
                    EncryptedFileHashes::with_sha256([0; 32]),
                ),
            },
        };
        bob.store().receive_room_key_bundle(&info, bundle, |_, _| {}).await.unwrap();
        assert!(!reads(&bob, &event).await);
    }
}
