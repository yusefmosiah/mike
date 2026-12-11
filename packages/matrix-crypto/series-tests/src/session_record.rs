//! The hybrid session record on an Olm session: pickles, stores and what the
//! session reports. Feature on only.

use matrix_sdk_crypto::{
    DeviceData, OlmError,
    olm::{Account, PickledSession, Session},
    store::{
        CryptoStore, MemoryStore,
        types::{Changes, DeviceChanges, PendingChanges},
    },
    types::EventEncryptionAlgorithm,
};
use matrix_sdk_test::async_test;
use ruma::{device_id, events::dummy::ToDeviceDummyEventContent, user_id};
use serde_json::json;
use vodozemac::olm::SessionConfig;

fn accounts() -> (Account, Account) {
    let alice = Account::with_device_id(user_id!("@alice:localhost"), device_id!("ALICE"));
    let mut bob = Account::with_device_id(user_id!("@bob:localhost"), device_id!("BOB"));
    bob.generate_one_time_keys(1);
    (alice, bob)
}

fn session(alice: &Account, bob: &Account, config: SessionConfig) -> Session {
    let otk = *bob.one_time_keys().values().next().unwrap();
    let bob_key = bob.identity_keys().curve25519;
    alice
        .create_outbound_session_helper(config, bob_key, otk, false, alice.device_keys())
        .unwrap()
}

/// A record in the session set-up crate's stored form, naming `peer`.
fn record(peer: &Account) -> pqolm::SessionRecord {
    serde_json::from_value(json!({
        "algorithm": pqolm::ALGORITHM,
        "role": "initiator",
        "kem_key_id": "kid1",
        "kem_last_resort": false,
        "one_time_fallback": false,
        "peer_user_id": peer.user_id(),
        "peer_device_id": peer.device_id(),
        "peer_curve25519": peer.identity_keys().curve25519.to_base64(),
        "peer_ed25519": peer.identity_keys().ed25519.to_base64(),
    }))
    .unwrap()
}

/// `session` with `record` attached through its pickle.
async fn with_record(
    alice: &Account,
    session: Session,
    record: pqolm::SessionRecord,
) -> Result<Session, String> {
    let mut pickle = session.pickle().await;
    pickle.hybrid_record = Some(record);
    // `SessionUnpickleError` is not exported; compare its message.
    Session::from_pickle(alice.device_keys(), pickle).map_err(|e| e.to_string())
}

async fn hybrid_session(alice: &Account, bob: &Account) -> Session {
    with_record(
        alice,
        session(alice, bob, SessionConfig::version_2()),
        record(bob),
    )
    .await
    .unwrap()
}

/// What upstream reports for a session without a record.
fn classical_algorithm(config: SessionConfig) -> EventEncryptionAlgorithm {
    #[cfg(feature = "experimental-algorithms")]
    if config.version() == 2 {
        return EventEncryptionAlgorithm::OlmV2Curve25519AesSha2;
    }
    let _ = config;
    EventEncryptionAlgorithm::OlmV1Curve25519AesSha2
}

#[async_test]
async fn test_record_survives_the_pickle() {
    let (alice, bob) = accounts();
    let session = hybrid_session(&alice, &bob).await;
    assert_eq!(session.hybrid_record(), Some(&record(&bob)));
    assert_eq!(session.algorithm().await.as_str(), pqolm::ALGORITHM);

    // Through JSON (the memory and IndexedDB stores) and through named
    // MessagePack (the SQLite store).
    let json = serde_json::to_string(&session.pickle().await).unwrap();
    let rmp = rmp_serde::to_vec_named(&session.pickle().await).unwrap();
    let pickles: [PickledSession; 2] = [
        serde_json::from_str(&json).unwrap(),
        rmp_serde::from_slice(&rmp).unwrap(),
    ];
    for pickle in pickles {
        let loaded = Session::from_pickle(alice.device_keys(), pickle).unwrap();
        assert_eq!(loaded.hybrid_record(), Some(&record(&bob)));
        assert_eq!(loaded.algorithm().await.as_str(), pqolm::ALGORITHM);
        assert_eq!(loaded.session_id(), session.session_id());
    }
}

#[async_test]
async fn test_a_session_without_a_record_is_never_hybrid() {
    let (alice, bob) = accounts();
    for config in [SessionConfig::version_1(), SessionConfig::version_2()] {
        let session = session(&alice, &bob, config);
        assert!(session.hybrid_record().is_none());
        assert_eq!(session.algorithm().await, classical_algorithm(config));

        // Its pickle is upstream's: no record member.
        let json = serde_json::to_value(session.pickle().await).unwrap();
        assert!(json.get("hybrid_record").is_none());
        let pickle = serde_json::from_value(json).unwrap();
        let loaded = Session::from_pickle(alice.device_keys(), pickle).unwrap();
        assert!(loaded.hybrid_record().is_none());
        assert_eq!(loaded.algorithm().await, classical_algorithm(config));
    }
}

#[async_test]
async fn test_an_old_pickle_without_the_record_member_loads() {
    let (alice, bob) = accounts();
    let mut json = serde_json::to_value(hybrid_session(&alice, &bob).await.pickle().await).unwrap();
    assert!(
        json.as_object_mut()
            .unwrap()
            .remove("hybrid_record")
            .is_some()
    );
    assert_eq!(
        json.as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "created_using_fallback_key",
            "creation_time",
            "last_use_time",
            "pickle",
            "sender_key"
        ]
    );
    let loaded =
        Session::from_pickle(alice.device_keys(), serde_json::from_value(json).unwrap()).unwrap();
    assert!(loaded.hybrid_record().is_none());
    assert_eq!(
        loaded.algorithm().await,
        classical_algorithm(SessionConfig::version_2())
    );
}

#[async_test]
async fn test_a_record_that_does_not_match_its_session_is_refused() {
    let (alice, bob) = accounts();
    let (carol, _) = accounts();
    let wrong_peer = with_record(
        &alice,
        session(&alice, &bob, SessionConfig::version_2()),
        record(&carol),
    );
    let mismatch = Err("the hybrid session record does not match the session".to_owned());
    assert_eq!(wrong_peer.await.map(|_| ()), mismatch);
    let olm_v1 = with_record(
        &alice,
        session(&alice, &bob, SessionConfig::version_1()),
        record(&bob),
    );
    assert_eq!(olm_v1.await.map(|_| ()), mismatch);

    // A record of another algorithm does not load at all.
    let mut json = serde_json::to_value(hybrid_session(&alice, &bob).await.pickle().await).unwrap();
    json["hybrid_record"]["algorithm"] = "m.olm.v1.curve25519-aes-sha2".into();
    assert!(serde_json::from_value::<PickledSession>(json).is_err());
}

#[async_test]
async fn test_record_survives_the_memory_store() {
    let (alice, bob) = accounts();
    let store = MemoryStore::new();
    store
        .save_pending_changes(PendingChanges {
            account: Some(alice.deep_clone()),
        })
        .await
        .unwrap();
    let own = DeviceChanges {
        new: vec![DeviceData::from_account(&alice)],
        ..Default::default()
    };
    store
        .save_changes(Changes {
            devices: own,
            ..Default::default()
        })
        .await
        .unwrap();

    let hybrid = hybrid_session(&alice, &bob).await;
    let (_, other) = accounts();
    let classical = session(&alice, &other, SessionConfig::version_2());
    let sessions = vec![hybrid.clone(), classical];
    store
        .save_changes(Changes {
            sessions,
            ..Default::default()
        })
        .await
        .unwrap();

    let bob_key = bob.identity_keys().curve25519.to_base64();
    let loaded = store.get_sessions(&bob_key).await.unwrap().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].session_id(), hybrid.session_id());
    assert_eq!(loaded[0].hybrid_record(), Some(&record(&bob)));
    assert_eq!(loaded[0].algorithm().await.as_str(), pqolm::ALGORITHM);

    let other_key = other.identity_keys().curve25519.to_base64();
    let loaded = store.get_sessions(&other_key).await.unwrap().unwrap();
    assert!(loaded[0].hybrid_record().is_none());
}

#[async_test]
async fn test_a_refused_send_leaves_the_session_unchanged() {
    let (alice, bob) = accounts();
    let mut hybrid = hybrid_session(&alice, &bob).await;
    let before = serde_json::to_string(&hybrid.pickle().await).unwrap();
    let bob_device = DeviceData::from_account(&bob);
    for _ in 0..2 {
        let result = hybrid
            .encrypt(
                &bob_device,
                "m.dummy",
                ToDeviceDummyEventContent::new(),
                None,
            )
            .await;
        // The record holds no `x.kem` for the pre-key message this would be.
        assert!(matches!(
            result,
            Err(OlmError::Hybrid(pqolm::Error::MissingKem))
        ));
    }
    // Neither the ratchet nor the last-use time moved.
    assert_eq!(
        serde_json::to_string(&hybrid.pickle().await).unwrap(),
        before
    );

    // A classical session's send is refused too, before its ratchet moves
    // (SPEC 12: no classical Olm).
    let (_, other) = accounts();
    let mut classical = session(&alice, &other, SessionConfig::version_2());
    let before = serde_json::to_string(&classical.pickle().await).unwrap();
    let other_device = DeviceData::from_account(&other);
    let result = classical
        .encrypt(&other_device, "m.dummy", ToDeviceDummyEventContent::new(), None)
        .await;
    assert!(
        matches!(&result, Err(OlmError::EventError(e)) if e.to_string().contains("unsupported")),
        "{result:?}"
    );
    assert_eq!(serde_json::to_string(&classical.pickle().await).unwrap(), before);

    // A hybrid session's send with its `x.kem` moves its ratchet, so the
    // comparisons above can see a change.
    let mut record = record(&bob);
    record.kem_ciphertext = Some(vec![7; pqolm::KEM_CIPHERTEXT_LEN]);
    let mut sending = with_record(&alice, session(&alice, &bob, SessionConfig::version_2()), record)
        .await
        .unwrap();
    let before = serde_json::to_string(&sending.pickle().await).unwrap();
    sending
        .encrypt(&bob_device, "m.dummy", ToDeviceDummyEventContent::new(), None)
        .await
        .unwrap();
    assert_ne!(serde_json::to_string(&sending.pickle().await).unwrap(), before);
}
