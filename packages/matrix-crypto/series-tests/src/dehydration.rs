//! Dehydrated devices with the feature on: refused, until S3.6 decides what
//! a dehydrated device does with hybrid prekeys. A dehydrated device would
//! upload ML-KEM prekeys whose seeds its dehydrated pickle does not carry,
//! so every way in returns `DehydrationError::HybridOlm` before anything is
//! made, stored or uploaded. Feature on only.

use matrix_sdk_crypto::{
    OlmMachine,
    dehydrated_devices::DehydrationError,
    store::types::DehydratedDeviceKey,
    types::requests::AnyOutgoingRequest,
};
use matrix_sdk_test::async_test;
use ruma::{api::client::dehydrated_device::DehydratedDeviceData, device_id, serde::Raw, user_id};
use serde_json::json;

async fn machine() -> OlmMachine {
    OlmMachine::new(user_id!("@alice:localhost"), device_id!("ALICEDEVICE")).await
}

/// The machine's outgoing requests, by kind, as a stable summary.
async fn requests(machine: &OlmMachine) -> Vec<String> {
    let mut kinds: Vec<String> = machine
        .outgoing_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| match r.request() {
            AnyOutgoingRequest::KeysUpload(u) => format!(
                "upload {} {}",
                u.one_time_keys.len(),
                u.fallback_keys.len()
            ),
            other => format!("{other:?}").chars().take(24).collect(),
        })
        .collect();
    kinds.sort();
    kinds
}

#[async_test]
async fn test_creating_a_dehydrated_device_is_refused() {
    let machine = machine().await;
    let before = requests(&machine).await;
    let error = machine.dehydrated_devices().create().await.unwrap_err();
    assert!(matches!(error, DehydrationError::HybridOlm), "{error:?}");
    assert_eq!(requests(&machine).await, before);
}

#[async_test]
async fn test_rehydrating_is_refused_before_the_data_is_read() {
    let machine = machine().await;
    let before = requests(&machine).await;
    // Not even valid dehydrated-device data: the refusal comes first.
    let data: Raw<DehydratedDeviceData> =
        Raw::from_json(serde_json::value::to_raw_value(&json!({ "algorithm": "none" })).unwrap());
    let error = machine
        .dehydrated_devices()
        .rehydrate(&DehydratedDeviceKey::new(), device_id!("DEHYDRATED"), data)
        .await
        .unwrap_err();
    assert!(matches!(error, DehydrationError::HybridOlm), "{error:?}");
    assert_eq!(requests(&machine).await, before);
}
