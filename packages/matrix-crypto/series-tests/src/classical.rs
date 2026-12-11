//! The classical claim path with the feature on.
//!
//! PINS CURRENT BEHAVIOUR; TO BE INVERTED BY S3.6: a build of this revision
//! still claims a classical one-time key from a stock peer. A peer that lists
//! only the hybrid algorithm was classed as a device without Olm until S3.4,
//! which inverted that pin: it now gets a claim of each kind. Feature on only.

use std::{collections::BTreeMap, iter, sync::Arc};

use matrix_sdk_crypto::{
    DeviceData, OlmMachine, OlmMachineBuilder,
    olm::Account,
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
    DeviceKeyAlgorithm, DeviceKeyId, OneTimeKeyAlgorithm, UserId,
    canonical_json::to_canonical_value, device_id, user_id,
};

/// A device that lists the stock algorithms, as a stock client publishes it.
fn stock_device(user: &UserId) -> DeviceData {
    let account = vodozemac::olm::Account::new();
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
    let mut keys = DeviceKeys::new(
        user.to_owned(),
        device.to_owned(),
        algorithms,
        keys,
        Signatures::new(),
    );
    // Signed as Matrix signs JSON: without `signatures` and `unsigned`.
    let mut signed = serde_json::to_value(&keys).unwrap();
    signed
        .as_object_mut()
        .unwrap()
        .retain(|k, _| k != "signatures" && k != "unsigned");
    let canonical = to_canonical_value(signed).unwrap().to_string();
    keys.signatures.add_signature(
        user.to_owned(),
        DeviceKeyId::from_parts(DeviceKeyAlgorithm::Ed25519, device),
        account.sign(&canonical),
    );
    DeviceData::try_from(&keys).unwrap()
}

/// A device of this build: it lists only the hybrid algorithms.
fn hybrid_only_device(user: &UserId) -> DeviceData {
    DeviceData::from_account(&Account::with_device_id(user, device_id!("HYBRID")))
}

/// A feature-on machine for Alice that knows `device`.
async fn machine_knowing(device: DeviceData) -> OlmMachine {
    let store = Arc::new(MemoryStore::new());
    let changes = Changes {
        devices: DeviceChanges {
            new: vec![device],
            ..Default::default()
        },
        ..Default::default()
    };
    store.save_changes(changes).await.unwrap();
    OlmMachineBuilder::new(user_id!("@alice:localhost"), device_id!("ALICE"))
        .with_crypto_store(store)
        .build()
        .await
        .unwrap()
}

/// PINS CURRENT BEHAVIOUR; TO BE INVERTED BY S3.6: a stock peer still gets
/// a classical one-time key claim.
#[async_test]
async fn test_pins_current_behaviour_a_stock_peer_still_gets_a_classical_claim() {
    let bob = user_id!("@bob:localhost");
    let device = stock_device(bob);
    assert!(device.supports_olm());
    let machine = machine_knowing(device).await;
    let (_, claim) = machine
        .get_missing_sessions(iter::once(bob))
        .await
        .unwrap()
        .expect("a claim for the stock peer");
    assert_eq!(
        claim.one_time_keys[bob][device_id!("STOCK")],
        OneTimeKeyAlgorithm::SignedCurve25519
    );
}

/// Inverted by S3.4 (it was "a hybrid-only peer is classed as non-Olm"): a
/// peer that lists only the hybrid algorithm is one a session can be set up
/// with, and gets a Curve25519 key claim from `get_missing_sessions` and an
/// ML-KEM prekey claim among the outgoing requests.
#[async_test]
async fn test_a_hybrid_only_peer_gets_a_claim_of_each_kind() {
    let bob = user_id!("@bob:localhost");
    let device = hybrid_only_device(bob);
    assert_eq!(device.algorithms().len(), 2);
    assert!(device.supports_olm());
    let machine = machine_knowing(device).await;
    let (_, claim) = machine
        .get_missing_sessions(iter::once(bob))
        .await
        .unwrap()
        .expect("a first claim for the hybrid peer");
    assert_eq!(
        claim.one_time_keys[bob][device_id!("HYBRID")],
        OneTimeKeyAlgorithm::SignedCurve25519
    );
    let second: Vec<_> = machine
        .outgoing_requests()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|r| match r.request() {
            AnyOutgoingRequest::KeysClaim(c) => {
                Some(c.one_time_keys[bob][device_id!("HYBRID")].clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        second,
        [OneTimeKeyAlgorithm::from(pqolm::KEM_KEY_ALGORITHM)]
    );
}
