//! A real build without the feature between two builds with it, on one
//! SQLite store: three ignored tests that `verify.sh` runs in order, each in
//! its own build, on the directory named by `MATRIX_CRYPTO_OFFON_DIR`.
//!
//! 1. With the feature: a device's first upload; its KEM keys are written
//!    beside the store.
//! 2. Without it: the same device syncs and uploads, which rewrites the
//!    account without the prekeys (and without what it kept).
//! 3. With it again: the loss is certain (the store's mark is set, the
//!    account has no prekeys), so new prekeys are made at the load and are
//!    the first upload: 50 one-time prekeys and a reusable one, none of them
//!    the old ones, with no restore state.

use std::{collections::BTreeMap, path::PathBuf};

use matrix_sdk_crypto::{
    DecryptionSettings, EncryptionSyncChanges, OlmMachine, OlmMachineBuilder, TrustRequirement,
    types::requests::AnyOutgoingRequest,
};
use matrix_sdk_sqlite::SqliteCryptoStore;
use ruma::{OneTimeKeyAlgorithm, UInt, api::client::keys::upload_keys, device_id, user_id};
use serde_json::{Value, json};

fn dir() -> PathBuf {
    std::env::var_os("MATRIX_CRYPTO_OFFON_DIR")
        .expect("MATRIX_CRYPTO_OFFON_DIR names the store's directory")
        .into()
}

async fn open() -> OlmMachine {
    let store = SqliteCryptoStore::open(dir(), None).await.unwrap();
    OlmMachineBuilder::new(user_id!("@bob:localhost"), device_id!("BOB"))
        .with_crypto_store(store)
        .build()
        .await
        .unwrap()
}

/// The homeserver's counts after an upload: 50 of each kind.
fn counts() -> &'static BTreeMap<OneTimeKeyAlgorithm, UInt> {
    let mut counts = BTreeMap::from([(OneTimeKeyAlgorithm::SignedCurve25519, UInt::from(50u8))]);
    #[cfg(feature = "x-hybrid-olm")]
    counts.insert(pqolm::KEM_KEY_ALGORITHM.into(), UInt::from(50u8));
    Box::leak(Box::new(counts))
}

/// Sends the machine's key upload, if any: its one-time and reusable keys.
async fn upload(machine: &OlmMachine) -> Option<Value> {
    for r in machine.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::KeysUpload(u) = r.request() {
            let body =
                json!({ "one_time_keys": u.one_time_keys, "fallback_keys": u.fallback_keys });
            let response = upload_keys::v3::Response::new(counts().clone());
            machine
                .mark_request_as_sent(r.request_id(), &response)
                .await
                .unwrap();
            return Some(body);
        }
    }
    None
}

/// A sync after a claim of one of the device's one-time keys.
async fn sync(machine: &OlmMachine) {
    let mut counts = counts().clone();
    counts.insert(OneTimeKeyAlgorithm::SignedCurve25519, UInt::from(49u8));
    let changes = EncryptionSyncChanges {
        to_device_events: vec![],
        changed_devices: Box::leak(Box::default()),
        one_time_keys_counts: Box::leak(Box::new(counts)),
        unused_fallback_keys: None,
        next_batch_token: None,
    };
    let settings = DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    };
    machine
        .receive_sync_changes(changes, &settings)
        .await
        .unwrap();
}

/// Whether the stored account (the SQLite store's row, unencrypted) has
/// `member`.
fn stored_has(member: &str) -> bool {
    let db = rusqlite::Connection::open(dir().join("matrix-sdk-crypto.sqlite3")).unwrap();
    let row: Vec<u8> = db
        .query_row("SELECT value FROM kv WHERE key = 'account'", (), |r| {
            r.get(0)
        })
        .unwrap();
    row.windows(member.len()).any(|w| w == member.as_bytes())
}

/// The KEM keys of an upload: one-time, then reusable.
#[cfg(feature = "x-hybrid-olm")]
fn kem_keys(upload: &Value) -> (Vec<String>, Vec<String>) {
    let keys = |section: &str| {
        let all = upload[section].as_object().into_iter().flatten();
        let prefix = format!("{}:", pqolm::KEM_KEY_ALGORITHM);
        all.filter(|(id, _)| id.starts_with(&prefix))
            .map(|(_, key)| key["key"].as_str().unwrap().to_owned())
            .collect()
    };
    (keys("one_time_keys"), keys("fallback_keys"))
}

#[cfg(feature = "x-hybrid-olm")]
#[tokio::test]
#[ignore = "step 1 of 3, run by verify.sh"]
async fn step_1_with_the_feature() {
    let machine = open().await;
    let sent = upload(&machine).await.expect("the first upload");
    let (one_time, reusable) = kem_keys(&sent);
    assert_eq!((one_time.len(), reusable.len()), (50, 1));
    sync(&machine).await;
    assert!(stored_has("hybrid_prekeys"));
    let keys = json!({ "one_time": one_time, "reusable": reusable });
    std::fs::write(dir().join("kem-keys.json"), keys.to_string()).unwrap();
}

#[cfg(not(feature = "x-hybrid-olm"))]
#[tokio::test]
#[ignore = "step 2 of 3, run by verify.sh"]
async fn step_2_without_the_feature() {
    assert!(stored_has("hybrid_prekeys"), "after step 1");
    let machine = open().await;
    sync(&machine).await;
    upload(&machine)
        .await
        .expect("a classical one-time key replaced");
    assert!(!stored_has("hybrid_prekeys") && !stored_has("hybrid_kept"));
}

#[cfg(feature = "x-hybrid-olm")]
#[tokio::test]
#[ignore = "step 3 of 3, run by verify.sh"]
async fn step_3_with_the_feature_again() {
    assert!(!stored_has("hybrid_prekeys"), "after step 2");
    let old: Value =
        serde_json::from_slice(&std::fs::read(dir().join("kem-keys.json")).unwrap()).unwrap();
    let old: Vec<&str> = ["one_time", "reusable"]
        .iter()
        .flat_map(|k| old[k].as_array().unwrap())
        .map(|k| k.as_str().unwrap())
        .collect();
    assert_eq!(old.len(), 51);
    let machine = open().await;
    let health = machine.hybrid_prekey_health().await.unwrap();
    assert!(!health.needs_retirement && health.last_error.is_none());
    assert!(stored_has("hybrid_prekeys"), "saved at the load");
    let sent = upload(&machine)
        .await
        .expect("the new prekeys, uploaded first");
    let (one_time, reusable) = kem_keys(&sent);
    assert_eq!((one_time.len(), reusable.len()), (50, 1));
    let new = one_time.iter().chain(&reusable);
    assert!(new.into_iter().all(|k| !old.contains(&k.as_str())));
    drop(machine);
    // Nothing more at the next start.
    assert!(upload(&open().await).await.is_none());
}
