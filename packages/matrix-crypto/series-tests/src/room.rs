//! Room events under the hybrid room algorithm. With the feature on they keep
//! their own name, and nothing encrypts or decrypts with it yet: no room key
//! can reach or leave a hybrid room, over a classical Olm session or any
//! other. Without the feature they are unknown content.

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

/// A machine holding a stock room's Megolm session (shared with itself only),
/// and one event it encrypted in that room, as an event.
async fn stock_room_event() -> (OlmMachine, Value) {
    let alice = OlmMachine::new(user_id!("@alice:example.org"), device_id!("ALICE")).await;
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

#[async_test]
async fn test_a_hybrid_labelled_room_event_does_not_decrypt_with_a_stock_room_key() {
    let (alice, stock) = stock_room_event().await;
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
        SetRoomSettingsError,
        store::types::RoomSettings,
        types::{EventEncryptionAlgorithm, events::room_key_withheld::RoomKeyWithheldContent},
    };

    use super::*;

    fn algorithm() -> EventEncryptionAlgorithm {
        pqolm::ROOM_ALGORITHM.into()
    }

    #[async_test]
    async fn test_a_hybrid_room_event_keeps_its_own_name() {
        let (_, stock) = stock_room_event().await;
        let event = relabelled(&stock);
        let content: RoomEncryptedEventContent =
            serde_json::from_value(event["content"].clone()).unwrap();
        assert_eq!(content.algorithm(), algorithm());
        let RoomEventEncryptionScheme::XMegolmV1AesSha2OlmMlkem768(megolm) = &content.scheme else {
            panic!("not the hybrid room variant: {:?}", content.scheme)
        };
        assert_eq!(
            Some(megolm.session_id.as_str()),
            stock["content"]["session_id"].as_str()
        );
        assert_eq!(serde_json::to_value(&content).unwrap(), event["content"]);

        // Its key is never requested from other devices.
        let parsed: EncryptedEvent = serde_json::from_value(event).unwrap();
        assert!(parsed.room_key_info(room()).is_none());
    }

    #[async_test]
    async fn test_a_hybrid_room_event_does_not_decrypt_with_its_megolm_session() {
        let (alice, stock) = stock_room_event().await;
        let session_id = stock["content"]["session_id"].as_str().unwrap();
        let session = alice
            .store()
            .get_inbound_group_session(room(), session_id)
            .await
            .unwrap()
            .unwrap();
        let stock_event: EncryptedEvent = serde_json::from_value(stock.clone()).unwrap();
        assert!(session.decrypt(&stock_event).await.is_ok());
        let hybrid: EncryptedEvent = serde_json::from_value(relabelled(&stock)).unwrap();
        assert!(session.decrypt(&hybrid).await.is_err());
    }

    #[async_test]
    async fn test_no_room_key_is_made_or_shared_for_a_hybrid_room() {
        let alice = OlmMachine::new(user_id!("@alice:example.org"), device_id!("ALICE")).await;
        let settings = EncryptionSettings {
            algorithm: algorithm(),
            ..Default::default()
        };
        let bob = user_id!("@bob:example.org");
        assert!(
            alice
                .share_room_key(room(), iter::once(bob), settings)
                .await
                .is_err()
        );
        // No group session exists, so nothing can be encrypted for the room.
        assert!(
            alice
                .store()
                .get_outbound_group_session(room())
                .await
                .unwrap()
                .is_none()
        );

        let room_settings = RoomSettings {
            algorithm: algorithm(),
            ..Default::default()
        };
        let refused = alice.set_room_settings(room(), &room_settings).await;
        assert!(matches!(
            refused,
            Err(SetRoomSettingsError::InvalidSettings)
        ));
    }

    #[test]
    fn test_a_withheld_notice_for_a_hybrid_room_does_not_panic() {
        let key = vodozemac::Curve25519PublicKey::from_bytes([1; 32]);
        let withheld = RoomKeyWithheldContent::new(
            algorithm(),
            WithheldCode::NoOlm,
            room().to_owned(),
            "session".to_owned(),
            key,
            device_id!("ALICE").to_owned(),
        );
        assert_eq!(
            withheld.algorithm(),
            EventEncryptionAlgorithm::MegolmV1AesSha2
        );
    }
}
