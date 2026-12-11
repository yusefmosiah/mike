//! Room events under the hybrid room algorithm. With the feature on they keep
//! their own name, rooms are encrypted only under it, and an event under the
//! stock name never decrypts (see also `hybrid_room`, end to end). Without
//! the feature they are unknown content.

use std::iter;

use matrix_sdk_crypto::{
    DecryptionSettings, EncryptionSettings, OlmMachine, RoomEventDecryptionResult,
    TrustRequirement,
    types::events::room::encrypted::{
        EncryptedEvent, RoomEncryptedEventContent, RoomEventEncryptionScheme,
    },
};
use matrix_sdk_test::async_test;
use ruma::{
    MilliSecondsSinceUnixEpoch, RoomId, device_id,
    events::{AnyMessageLikeEventContent, room::message::RoomMessageEventContent},
    room_id,
    serde::Raw,
    user_id,
};
use serde_json::{Value, json};

fn room() -> &'static RoomId {
    room_id!("!test:example.org")
}

fn untrusted() -> DecryptionSettings {
    DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    }
}

/// A machine holding its room's Megolm session (shared with itself only),
/// and one event it encrypted in that room, as an event: under the stock
/// algorithm without the feature, the hybrid one with it.
async fn room_event() -> (OlmMachine, Value) {
    let alice = OlmMachine::new(user_id!("@alice:example.org"), device_id!("ALICE")).await;
    #[cfg(feature = "x-hybrid-olm")]
    crate::trust::cross_sign(&alice).await;
    alice
        .share_room_key(room(), iter::empty(), EncryptionSettings::default())
        .await
        .unwrap();
    let content =
        AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent::text_plain("hi"));
    let encrypted = alice.encrypt_room_event(room(), content).await.unwrap();
    let event = json!({
        "event_id": "$event:example.org",
        "origin_server_ts": MilliSecondsSinceUnixEpoch::now(),
        "sender": alice.user_id(),
        "type": "m.room.encrypted",
        "content": encrypted.content.deserialize_as_unchecked::<Value>().unwrap(),
    });
    (alice, event)
}

/// `event` with its content relabelled under the hybrid room algorithm.
#[cfg(not(feature = "x-hybrid-olm"))]
fn relabelled(event: &Value) -> Value {
    let mut event = event.clone();
    event["content"]["algorithm"] = pqolm::ROOM_ALGORITHM.into();
    event
}

fn raw(event: &Value) -> Raw<EncryptedEvent> {
    serde_json::from_value(event.clone()).unwrap()
}

async fn decrypts(machine: &OlmMachine, event: &Value) -> bool {
    let result = machine
        .try_decrypt_room_event(&raw(event), room(), &untrusted())
        .await
        .unwrap();
    matches!(result, RoomEventDecryptionResult::Decrypted(_))
}

#[cfg(not(feature = "x-hybrid-olm"))]
#[async_test]
async fn test_a_hybrid_labelled_room_event_does_not_decrypt_with_a_stock_room_key() {
    let (alice, stock) = room_event().await;
    // Control: the stock event decrypts with the key the machine holds.
    assert!(decrypts(&alice, &stock).await);

    let hybrid = relabelled(&stock);
    assert!(!decrypts(&alice, &hybrid).await);
    assert!(
        alice
            .decrypt_room_event(&raw(&hybrid), room(), &untrusted())
            .await
            .is_err()
    );
    assert!(
        !alice
            .is_room_key_available(&raw(&hybrid), room())
            .await
            .unwrap()
    );
    assert!(
        alice
            .get_room_event_encryption_info(&raw(&hybrid), room())
            .await
            .is_err()
    );
}

#[cfg(not(feature = "x-hybrid-olm"))]
#[test]
fn test_a_hybrid_room_event_is_unknown_without_the_feature() {
    let content =
        json!({ "algorithm": pqolm::ROOM_ALGORITHM, "ciphertext": "AwgA", "session_id": "s" });
    let parsed: RoomEncryptedEventContent = serde_json::from_value(content.clone()).unwrap();
    assert!(matches!(
        parsed.scheme,
        RoomEventEncryptionScheme::Unknown(_)
    ));
    assert_eq!(serde_json::to_value(&parsed).unwrap(), content);
}

#[cfg(feature = "x-hybrid-olm")]
mod hybrid {
    use matrix_sdk_common::deserialized_responses::WithheldCode;
    use matrix_sdk_crypto::{
        store::types::RoomSettings,
        types::{EventEncryptionAlgorithm, events::room_key_withheld::RoomKeyWithheldContent},
    };

    use super::*;

    fn algorithm() -> EventEncryptionAlgorithm {
        pqolm::ROOM_ALGORITHM.into()
    }

    /// `event` with its content relabelled under the stock room algorithm.
    fn as_stock(event: &Value) -> Value {
        let mut event = event.clone();
        event["content"]["algorithm"] = "m.megolm.v1.aes-sha2".into();
        event
    }

    #[async_test]
    async fn test_a_room_event_is_encrypted_under_the_hybrid_name_and_keeps_it() {
        let (alice, event) = room_event().await;
        assert_eq!(event["content"]["algorithm"], pqolm::ROOM_ALGORITHM);
        let content: RoomEncryptedEventContent =
            serde_json::from_value(event["content"].clone()).unwrap();
        assert_eq!(content.algorithm(), algorithm());
        let RoomEventEncryptionScheme::XMegolmV1AesSha2OlmMlkem768(_) = &content.scheme else {
            panic!("not the hybrid room variant: {:?}", content.scheme)
        };
        assert_eq!(serde_json::to_value(&content).unwrap(), event["content"]);
        assert!(decrypts(&alice, &event).await);

        // Its key is never requested from other devices.
        let parsed: EncryptedEvent = serde_json::from_value(event).unwrap();
        assert!(parsed.room_key_info(room()).is_none());
    }

    #[async_test]
    async fn test_a_stock_labelled_event_does_not_decrypt_with_a_hybrid_session() {
        let (alice, event) = room_event().await;
        let session_id = event["content"]["session_id"].as_str().unwrap();
        let session = alice
            .store()
            .get_inbound_group_session(room(), session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.algorithm(), &algorithm(), "its key came the hybrid way");
        let hybrid: EncryptedEvent = serde_json::from_value(event.clone()).unwrap();
        assert!(session.decrypt(&hybrid).await.is_ok());
        let stock = as_stock(&event);
        let parsed: EncryptedEvent = serde_json::from_value(stock.clone()).unwrap();
        assert!(session.decrypt(&parsed).await.is_err());
        assert!(!decrypts(&alice, &stock).await);
        assert!(alice.decrypt_room_event(&raw(&stock), room(), &untrusted()).await.is_err());
        assert!(!alice.is_room_key_available(&raw(&stock), room()).await.unwrap());
        assert!(alice.get_room_event_encryption_info(&raw(&stock), room()).await.is_err());
    }

    #[async_test]
    async fn test_no_room_key_is_made_for_a_stock_room() {
        let alice = OlmMachine::new(user_id!("@alice:example.org"), device_id!("ALICE")).await;
        crate::trust::cross_sign(&alice).await;
        let stock = EncryptionSettings {
            algorithm: EventEncryptionAlgorithm::MegolmV1AesSha2,
            ..Default::default()
        };
        let bob = user_id!("@bob:example.org");
        let refused = alice.share_room_key(room(), iter::once(bob), stock).await;
        assert!(refused.is_err(), "{refused:?}");
        assert!(
            alice
                .store()
                .get_outbound_group_session(room())
                .await
                .unwrap()
                .is_none()
        );
        // The hybrid algorithm is a room setting a room may have.
        let room_settings = RoomSettings {
            algorithm: algorithm(),
            ..Default::default()
        };
        alice.set_room_settings(room(), &room_settings).await.unwrap();
        assert_eq!(
            EncryptionSettings::default().algorithm,
            algorithm(),
            "the default"
        );
    }

    /// A notice for a hybrid room carries the hybrid name (recorded in the
    /// session set-up crate's specification, implementation notes).
    #[test]
    fn test_a_withheld_notice_for_a_hybrid_room_carries_its_name() {
        let key = vodozemac::Curve25519PublicKey::from_bytes([1; 32]);
        let withheld = RoomKeyWithheldContent::new(
            algorithm(),
            WithheldCode::Unverified,
            room().to_owned(),
            "session".to_owned(),
            key,
            device_id!("ALICE").to_owned(),
        );
        assert_eq!(withheld.algorithm(), algorithm());
        let json = serde_json::to_value(&withheld).unwrap();
        assert_eq!(json["algorithm"], pqolm::ROOM_ALGORITHM);
        assert_eq!(json["code"], "m.unverified");
        assert_eq!(json["room_id"], room().as_str());
        assert_eq!(json["session_id"], "session");
    }
}
