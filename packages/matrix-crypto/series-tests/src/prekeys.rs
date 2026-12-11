//! The hybrid prekeys of an account: what the key upload carries, the counts
//! a homeserver reports, rotation of the reusable pair, retirement after a
//! restore, and how the prekey store is saved and loaded. Feature on only.

use std::{collections::BTreeMap, sync::Arc};

use matrix_sdk_crypto::{
    DecryptionSettings, EncryptionSyncChanges, OlmMachine, OlmMachineBuilder, TrustRequirement,
    olm::{Account, PickledAccount},
    store::{CryptoStore, MemoryStore, types::PendingChanges},
    types::requests::AnyOutgoingRequest,
};
use matrix_sdk_test::async_test;
use ruma::{
    DeviceId, MilliSecondsSinceUnixEpoch, OneTimeKeyAlgorithm, OwnedTransactionId, UInt, UserId,
    api::client::{keys::upload_keys, sync::sync_events::DeviceLists},
    device_id, user_id,
};
use serde_json::{Map, Value, json};

const KEM: &str = pqolm::KEM_KEY_ALGORITHM;
const CURVE: &str = "signed_curve25519";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

fn alice() -> (&'static UserId, &'static DeviceId) {
    (user_id!("@alice:localhost"), device_id!("ALICEDEVICE"))
}

/// The key upload as JSON, split by key kind: (`device_keys`,
/// `one_time_keys`, `fallback_keys`), each map keyed by the full key id.
#[derive(Debug, Clone, PartialEq)]
struct Upload {
    id: OwnedTransactionId,
    body: Value,
}

impl Upload {
    fn of(&self, section: &str, kind: &str) -> Map<String, Value> {
        self.body[section]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(k, _)| k.split(':').next() == Some(kind))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

async fn upload(machine: &OlmMachine) -> Option<Upload> {
    machine
        .outgoing_requests()
        .await
        .unwrap()
        .into_iter()
        .find_map(|r| match r.request() {
            AnyOutgoingRequest::KeysUpload(req) => Some(Upload {
                id: r.request_id().to_owned(),
                body: json!({
                    "device_keys": req.device_keys,
                    "one_time_keys": req.one_time_keys,
                    "fallback_keys": req.fallback_keys,
                }),
            }),
            _ => None,
        })
}

fn counts(curve: u64, kem: Option<u64>) -> BTreeMap<OneTimeKeyAlgorithm, UInt> {
    let mut c = BTreeMap::from([(
        OneTimeKeyAlgorithm::SignedCurve25519,
        UInt::new(curve).unwrap(),
    )]);
    if let Some(kem) = kem {
        c.insert(KEM.into(), UInt::new(kem).unwrap());
    }
    c
}

/// A successful upload: the homeserver now holds `kem` ML-KEM one-time keys.
async fn upload_succeeds(machine: &OlmMachine, upload: &Upload, kem: u64) {
    let response = upload_keys::v3::Response::new(counts(50, Some(kem)));
    machine
        .mark_request_as_sent(&upload.id, &response)
        .await
        .unwrap();
}

async fn sync(machine: &OlmMachine, counts: &BTreeMap<OneTimeKeyAlgorithm, UInt>, unused: &[&str]) {
    let unused: Vec<OneTimeKeyAlgorithm> = unused.iter().map(|k| (*k).into()).collect();
    let changes = EncryptionSyncChanges {
        to_device_events: vec![],
        changed_devices: &DeviceLists::new(),
        one_time_keys_counts: counts,
        unused_fallback_keys: Some(&unused),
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

/// A machine whose first upload succeeded.
async fn published(store: Option<Arc<MemoryStore>>) -> OlmMachine {
    let (user, device) = alice();
    let mut builder = OlmMachineBuilder::new(user, device);
    if let Some(store) = store {
        builder = builder.with_crypto_store(store);
    }
    let machine = builder.build().await.unwrap();
    let first = upload(&machine).await.unwrap();
    upload_succeeds(&machine, &first, 50).await;
    assert_eq!(upload(&machine).await, None);
    machine
}

fn at(ms: u64) -> MilliSecondsSinceUnixEpoch {
    MilliSecondsSinceUnixEpoch(UInt::new(ms).unwrap())
}

fn ms(t: MilliSecondsSinceUnixEpoch) -> u64 {
    t.get().into()
}

/// The account's own Curve25519 fallback keys, read through its pickle.
fn fallback_keys(account: &Account) -> pqolm::FallbackKeys {
    let inner = vodozemac::olm::Account::from_pickle(account.pickle().pickle);
    pqolm::fallback_keys(&inner).unwrap()
}

fn published_account() -> Account {
    let (user, device) = alice();
    let mut account = Account::with_device_id(user, device);
    account.mark_keys_as_published();
    account
}

fn kem_fallback_ids(account: &Account) -> Vec<String> {
    let (_, _, fallback) = account.keys_for_upload();
    fallback
        .keys()
        .filter(|k| k.algorithm().as_str() == KEM)
        .map(|k| k.key_name().to_string())
        .collect()
}

#[async_test]
async fn test_the_first_upload_carries_the_signed_prekeys() {
    let (user, device) = alice();
    let machine = OlmMachine::new(user, device).await;
    let up = upload(&machine).await.unwrap();

    assert_eq!(up.of("one_time_keys", CURVE).len(), 50);
    assert_eq!(up.of("fallback_keys", CURVE).len(), 1);
    let one_time = up.of("one_time_keys", KEM);
    let fallback = up.of("fallback_keys", KEM);
    assert_eq!((one_time.len(), fallback.len()), (50, 1));

    // Every object is the crate's own, checked by the crate against the
    // device keys of the same upload.
    let device_keys = up.body["device_keys"].to_string();
    let verified =
        pqolm::VerifiedDevice::from_signed_json(&device_keys, user.as_str(), device.as_str())
            .unwrap();
    for (section, last_resort) in [(&one_time, false), (&fallback, true)] {
        for (name, object) in section {
            let id = name.strip_prefix(&format!("{KEM}:")).unwrap();
            let prekey =
                pqolm::KemPrekey::from_signed_json(&object.to_string(), id, &verified).unwrap();
            assert_eq!(prekey.is_last_resort(), last_resort, "{name}");
        }
    }
}

/// The JSON shape `infra/matrix-local/proof.mjs` shows a stock homeserver
/// storing, counting and serving: `x.mlkem768:<id>` names in `one_time_keys`
/// and `fallback_keys`, each a signed object, `fallback: true` on the
/// last-resort one. With `HYBRID_UPLOAD_BODY_OUT` set, the body is written
/// there (for a check against a real homeserver).
#[async_test]
async fn test_the_upload_body_has_the_shape_homeservers_accept() {
    let (user, device) = alice();
    let machine = OlmMachine::new(user, device).await;
    let up = upload(&machine).await.unwrap();
    let signatures_by = |o: &Value| {
        o["signatures"][user.as_str()]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    for (section, fallback) in [("one_time_keys", false), ("fallback_keys", true)] {
        for (name, object) in up.of(section, KEM) {
            let id = name.split_once(':').unwrap().1;
            let mut members: Vec<&str> = object
                .as_object()
                .unwrap()
                .keys()
                .map(|k| k.as_str())
                .collect();
            members.sort_unstable();
            let mut expected = vec![
                "algorithm",
                "device_id",
                "key",
                "key_id",
                "signatures",
                "user_id",
            ];
            if fallback {
                expected.push("fallback");
                expected.sort_unstable();
                assert_eq!(object["fallback"], json!(true));
            }
            assert_eq!(members, expected, "{name}");
            assert_eq!(object["algorithm"], json!(KEM));
            assert_eq!(
                (object["user_id"].as_str(), object["device_id"].as_str()),
                (Some(user.as_str()), Some(device.as_str()))
            );
            assert_eq!(object["key_id"], json!(id));
            let key = vodozemac::base64_decode(object["key"].as_str().unwrap()).unwrap();
            assert_eq!(key.len(), pqolm::KEM_PUBLIC_LEN);
            assert_eq!(signatures_by(&object), vec![format!("ed25519:{device}")]);
        }
    }
    if let Some(path) = std::env::var_os("HYBRID_UPLOAD_BODY_OUT") {
        std::fs::write(path, serde_json::to_vec(&up.body).unwrap()).unwrap();
    }
}

#[async_test]
async fn test_counts_below_25_top_up_to_50_and_25_or_more_upload_nothing() {
    let machine = published(None).await;
    for kem in [50, 25] {
        sync(&machine, &counts(50, Some(kem)), &[CURVE, KEM]).await;
        assert_eq!(upload(&machine).await, None, "{kem}");
    }
    sync(&machine, &counts(50, Some(24)), &[CURVE, KEM]).await;
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("one_time_keys", KEM).len(), 26);
    assert!(up.of("one_time_keys", CURVE).is_empty());
    assert!(up.body["fallback_keys"].as_object().unwrap().is_empty());
    upload_succeeds(&machine, &up, 50).await;
    assert_eq!(upload(&machine).await, None);
}

#[async_test]
async fn test_a_count_the_homeserver_omits_is_zero() {
    let machine = published(None).await;
    sync(&machine, &counts(50, None), &[CURVE, KEM]).await;
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("one_time_keys", KEM).len(), 50);
}

#[async_test]
async fn test_a_failed_upload_marks_nothing_and_the_next_request_resends_the_same_objects() {
    let (user, device) = alice();
    let machine = OlmMachine::new(user, device).await;
    let first = upload(&machine).await.unwrap();
    // The upload failed: no response reaches the machine.
    let again = upload(&machine).await.unwrap();
    assert_eq!(again.body, first.body);
    // Nor does a sync in between change what is waiting.
    sync(&machine, &counts(0, Some(0)), &[]).await;
    assert_eq!(upload(&machine).await.unwrap().body, first.body);
    upload_succeeds(&machine, &again, 50).await;
    assert_eq!(upload(&machine).await, None);
}

#[test]
fn test_the_pair_rotates_after_use() {
    for unused in [vec![CURVE], vec![KEM]] {
        let mut account = published_account();
        let first_lr = account
            .hybrid_prekeys()
            .current_last_resort_id()
            .unwrap()
            .to_owned();
        let first_fb = fallback_keys(&account).current.unwrap();
        let now = MilliSecondsSinceUnixEpoch::now();
        let unused_kinds: Vec<OneTimeKeyAlgorithm> = unused.iter().map(|k| (*k).into()).collect();
        // Both still unused: nothing to do.
        let both: Vec<OneTimeKeyAlgorithm> = vec![CURVE.into(), KEM.into()];
        account.hybrid_receive_key_counts(&counts(50, Some(50)), Some(&both), true, now);
        assert_eq!(kem_fallback_ids(&account), Vec::<String>::new());
        // One kind handed out: the pair is replaced together.
        account.hybrid_receive_key_counts(&counts(50, Some(50)), Some(&unused_kinds), true, now);
        let new_lr = kem_fallback_ids(&account);
        assert_eq!(new_lr.len(), 1);
        assert_ne!(new_lr[0], first_lr);
        let (_, _, fallback) = account.keys_for_upload();
        assert!(
            fallback
                .keys()
                .any(|k| k.algorithm() == OneTimeKeyAlgorithm::SignedCurve25519)
        );
        assert_eq!(
            fallback_keys(&account).current.map(|k| k != first_fb),
            Some(true)
        );
        assert_eq!(fallback_keys(&account).previous, Some(first_fb));
        assert_eq!(
            account.hybrid_prekeys().last_resort_ids(),
            vec![first_lr, new_lr[0].clone()]
        );
    }
}

#[test]
fn test_the_pair_rotates_after_7_days_and_the_previous_pair_is_erased_after_14() {
    let mut account = published_account();
    let t0 = ms(MilliSecondsSinceUnixEpoch::now());
    let first_lr = account
        .hybrid_prekeys()
        .current_last_resort_id()
        .unwrap()
        .to_owned();
    let first_fb = fallback_keys(&account).current.unwrap();
    let tick = |account: &mut Account, t: u64| {
        account.hybrid_receive_key_counts(&counts(50, Some(50)), None, false, at(t))
    };

    tick(&mut account, t0 + 7 * DAY_MS - 60_000);
    assert!(
        kem_fallback_ids(&account).is_empty(),
        "rotated before 7 days"
    );
    let t1 = t0 + 7 * DAY_MS + 60_000;
    tick(&mut account, t1);
    let second_lr = kem_fallback_ids(&account)
        .pop()
        .expect("rotated after 7 days");
    let second_fb = fallback_keys(&account).current.unwrap();
    assert_eq!(fallback_keys(&account).previous, Some(first_fb));
    account.mark_keys_as_published();

    // The previous pair stays through its grace...
    tick(&mut account, t1 + 7 * DAY_MS - 60_000);
    assert_eq!(
        account.hybrid_prekeys().last_resort_ids(),
        vec![first_lr.clone(), second_lr.clone()]
    );
    // ...and is erased once it is over (a device offline since then: online,
    // the next 7-day rotation erases it first, as at most two pairs are held).
    tick(&mut account, t1 + 14 * DAY_MS);
    let ids = account.hybrid_prekeys().last_resort_ids();
    assert!(!ids.contains(&first_lr));
    assert_eq!(ids[0], second_lr);
    assert_eq!(fallback_keys(&account).previous, Some(second_fb));
    assert!(!fallback_keys(&account).contains(&first_fb));
}

#[async_test]
async fn test_retire_after_restore_replaces_both_reusable_keys_at_once() {
    let machine = published(None).await;
    assert_eq!(
        machine.hybrid_prekey_health().await.unwrap(),
        pqolm::maintenance::Health::default()
    );
    machine.hybrid_retire_after_restore().await.unwrap();
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("fallback_keys", KEM).len(), 1);
    assert_eq!(up.of("fallback_keys", CURVE).len(), 1);
    assert!(up.body["one_time_keys"].as_object().unwrap().is_empty());
    upload_succeeds(&machine, &up, 50).await;

    // At the account: no previous pair is kept, and nothing else changed.
    let mut account = published_account();
    let first_fb = fallback_keys(&account).current.unwrap();
    let one_time = account.hybrid_prekeys().len() - 1;
    account
        .hybrid_retire_after_restore(MilliSecondsSinceUnixEpoch::now())
        .unwrap();
    assert_eq!(account.hybrid_prekeys().last_resort_ids().len(), 1);
    assert_eq!(account.hybrid_prekeys().len() - 1, one_time);
    let fb = fallback_keys(&account);
    assert_eq!(fb.previous, None);
    assert_ne!(fb.current, Some(first_fb));
}

/// The account and its prekeys go to the store as one value, through the
/// transaction every account change takes, and come back as they went.
#[async_test]
async fn test_the_prekeys_survive_save_and_load_on_the_memory_store() {
    let store = Arc::new(MemoryStore::new());
    let machine = published(Some(store.clone())).await;
    sync(&machine, &counts(50, Some(10)), &[CURVE]).await;
    let pending = upload(&machine).await.unwrap();
    let stored = store.load_account().await.unwrap().unwrap();
    let ids = stored.hybrid_prekeys().unpublished_ids();
    assert_eq!(ids.len(), 40 + 1);
    let generation = stored.hybrid_prekeys().generation();
    assert!(generation >= 3, "{generation}");
    drop(machine);

    // A second machine on the same store: the same keys wait for upload.
    let (user, device) = alice();
    let machine = OlmMachineBuilder::new(user, device)
        .with_crypto_store(store.clone())
        .build()
        .await
        .unwrap();
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.body, pending.body);
    upload_succeeds(&machine, &up, 50).await;
    assert_eq!(upload(&machine).await, None);
    let stored = store.load_account().await.unwrap().unwrap();
    assert!(stored.hybrid_prekeys().unpublished_ids().is_empty());
    assert_eq!(stored.hybrid_prekeys().generation(), generation + 1);
    assert_eq!(stored.hybrid_prekeys().last_resort_ids().len(), 2);
    assert!(!stored.hybrid_prekey_health().needs_retirement);
}

/// Every pickle of an account is a write prepared by the session set-up
/// crate: it stores the next generation, and an account loaded from it is
/// at that generation.
#[async_test]
async fn test_every_pickle_is_a_prepared_write() {
    let account = published_account();
    assert_eq!(account.hybrid_prekeys().generation(), 0);
    assert_eq!(account.hybrid_pending_write(), None);
    let pickle = account.pickle();
    assert_eq!(pickle.hybrid_prekeys.as_ref().unwrap().generation(), 1);
    let loaded = Account::from_pickle(pickle).unwrap();
    assert_eq!(loaded.hybrid_prekeys().generation(), 1);
    assert_eq!(loaded.pickle().hybrid_prekeys.unwrap().generation(), 2);

    // Saved directly (no transaction), the same.
    let store = MemoryStore::new();
    store
        .save_pending_changes(PendingChanges {
            account: Some(loaded),
        })
        .await
        .unwrap();
    let again = store.load_account().await.unwrap().unwrap();
    assert_eq!(again.hybrid_prekeys().generation(), 2);
}

#[test]
fn test_the_pickle_round_trips_through_json_and_named_messagepack() {
    let mut account = published_account();
    account.hybrid_receive_key_counts(
        &counts(50, Some(0)),
        Some(&[]),
        true,
        MilliSecondsSinceUnixEpoch::now(),
    );
    let expect = (
        account.hybrid_prekeys().last_resort_ids(),
        account.hybrid_prekeys().unpublished_ids(),
    );
    let json = serde_json::to_string(&account.pickle()).unwrap();
    let from_json =
        Account::from_pickle(serde_json::from_str::<PickledAccount>(&json).unwrap()).unwrap();
    let msgpack = rmp_serde::to_vec_named(&account.pickle()).unwrap();
    let from_msgpack =
        Account::from_pickle(rmp_serde::from_slice::<PickledAccount>(&msgpack).unwrap()).unwrap();
    for loaded in [from_json, from_msgpack] {
        let got = (
            loaded.hybrid_prekeys().last_resort_ids(),
            loaded.hybrid_prekeys().unpublished_ids(),
        );
        assert_eq!(got, expect);
        assert_eq!(
            loaded.hybrid_prekeys().len(),
            account.hybrid_prekeys().len()
        );
        assert!(!loaded.hybrid_prekey_health().needs_retirement);
    }
}

/// An account as an upstream build saved it: no prekey store, and (as
/// upstream's own timer makes one wherever the homeserver supports them) a
/// published Curve25519 fallback key unless `with_fallback` is false.
fn classical_account(with_fallback: bool) -> (Account, Option<vodozemac::Curve25519PublicKey>) {
    let (user, device) = alice();
    let mut inner = vodozemac::olm::Account::new();
    if with_fallback {
        inner.generate_fallback_key();
    }
    inner.mark_keys_as_published();
    let old = pqolm::fallback_keys(&inner).unwrap().current;
    let pickle = json!({
        "user_id": user,
        "device_id": device,
        "pickle": inner.pickle(),
        "shared": true,
        "uploaded_signed_key_count": 50,
        "creation_local_time": 0,
        "fallback_key_creation_timestamp": 0,
    });
    let account = Account::from_pickle(serde_json::from_value(pickle).unwrap()).unwrap();
    (account, old)
}

/// A classical account gets its prekey store when it is loaded: the supply
/// and a reusable pair, waiting for its first upload. Its old fallback key
/// is kept beside the new pair through the grace period (to-device messages
/// queued for the device on it are read after the sync's key counts), but
/// is not uploaded again.
#[test]
fn test_a_classical_account_gets_its_store_when_loaded() {
    for with_fallback in [true, false] {
        let (account, old) = classical_account(with_fallback);
        let health = account.hybrid_prekey_health();
        assert_eq!(
            (
                health.needs_retirement,
                health.waiting_for_upload,
                health.last_error
            ),
            (false, true, None)
        );
        assert_eq!(account.hybrid_prekeys().unpublished_ids().len(), 50 + 1);
        assert_eq!(kem_fallback_ids(&account).len(), 1);
        let fb = fallback_keys(&account);
        assert_eq!(fb.previous, old);
        assert!(fb.current.is_some() && fb.current != old);
        // Saved and loaded, nothing more is made.
        let loaded = Account::from_pickle(account.pickle()).unwrap();
        assert_eq!(
            loaded.hybrid_prekeys().unpublished_ids(),
            account.hybrid_prekeys().unpublished_ids()
        );
        assert_eq!(fallback_keys(&loaded), fb);
    }
}

/// The reviewer's migration case at the machine: a classical account, on
/// its first sync after the switch, uploads the ML-KEM supply and a new
/// pair (a last-resort prekey and a new Curve25519 fallback key), and the
/// old fallback key is no longer the one the homeserver hands out.
#[async_test]
async fn test_a_migrated_account_uploads_a_new_pair_on_its_first_sync() {
    let (account, old) = classical_account(true);
    let old = old.unwrap();
    let store = Arc::new(MemoryStore::new());
    store
        .save_pending_changes(PendingChanges {
            account: Some(account),
        })
        .await
        .unwrap();
    let (user, device) = alice();
    let machine = OlmMachineBuilder::new(user, device)
        .with_crypto_store(store.clone())
        .build()
        .await
        .unwrap();
    // The homeserver still holds the old fallback key, unused, and no
    // ML-KEM key of any kind.
    sync(&machine, &counts(50, None), &[CURVE]).await;
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("one_time_keys", KEM).len(), 50);
    assert!(up.of("one_time_keys", CURVE).is_empty());
    assert_eq!(up.of("fallback_keys", KEM).len(), 1);
    let curve = up.of("fallback_keys", CURVE);
    assert_eq!(curve.len(), 1);
    let uploaded = curve.values().next().unwrap()["key"].as_str().unwrap();
    assert_ne!(uploaded, old.to_base64());
    upload_succeeds(&machine, &up, 50).await;
    assert_eq!(upload(&machine).await, None);
    let stored = store.load_account().await.unwrap().unwrap();
    assert_eq!(
        stored.hybrid_prekey_health(),
        pqolm::maintenance::Health::default()
    );
    let fb = fallback_keys(&stored);
    assert_eq!(fb.current.map(|k| k.to_base64()), Some(uploaded.to_owned()));
    assert_eq!(fb.previous, Some(old));
}

/// A restore that changed the account's fallback keys behind the store's
/// back: the state is reported, not only logged, and nothing rotates until
/// the retirement, which waits for keys already made to be uploaded.
#[test]
fn test_needing_retirement_is_reported_until_retired() {
    let mut pickle = published_account().pickle();
    let mut inner = vodozemac::olm::Account::from_pickle(pickle.pickle);
    inner.generate_fallback_key();
    pickle.pickle = inner.pickle();
    let mut account = Account::from_pickle(pickle).unwrap();
    let health = account.hybrid_prekey_health();
    assert!(health.needs_retirement);
    assert_eq!(health.last_error, Some(pqolm::Error::NeedsRetirement));
    let now = MilliSecondsSinceUnixEpoch::now();
    account.hybrid_receive_key_counts(&counts(50, Some(50)), Some(&[]), true, now);
    assert_eq!(
        account.hybrid_prekey_health().last_error,
        Some(pqolm::Error::NeedsRetirement)
    );
    // The fallback key made behind its back is unpublished: retiring now
    // could have the new pair marked published unsent.
    assert_eq!(
        account.hybrid_retire_after_restore(now).unwrap_err(),
        pqolm::Error::WaitingForUpload
    );
    account.mark_keys_as_published();
    account.hybrid_retire_after_restore(now).unwrap();
    let health = account.hybrid_prekey_health();
    assert_eq!(
        (
            health.needs_retirement,
            health.waiting_for_upload,
            health.last_error
        ),
        (false, true, None)
    );
}

/// The key upload response always carries the counts; an algorithm it
/// leaves out has no keys on the homeserver.
#[async_test]
async fn test_an_upload_response_without_the_hybrid_count_means_none() {
    let (user, device) = alice();
    let machine = OlmMachine::new(user, device).await;
    let first = upload(&machine).await.unwrap();
    let response = upload_keys::v3::Response::new(counts(50, None));
    machine
        .mark_request_as_sent(&first.id, &response)
        .await
        .unwrap();
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("one_time_keys", KEM).len(), 50);
    assert!(up.of("one_time_keys", CURVE).is_empty());
    // Present, the count is taken as it is.
    upload_succeeds(&machine, &up, 50).await;
    assert_eq!(upload(&machine).await, None);
}

/// Through the sync path: a homeserver that reports the fallback key handed
/// out gets a new pair in the next upload.
#[async_test]
async fn test_a_sync_reporting_the_fallback_key_handed_out_rotates_the_pair() {
    let machine = published(None).await;
    let before = machine.hybrid_prekey_health().await.unwrap();
    assert_eq!(before, pqolm::maintenance::Health::default());
    for unused in [&[KEM][..], &[CURVE][..]] {
        sync(&machine, &counts(50, Some(50)), unused).await;
        let up = upload(&machine).await.unwrap();
        assert_eq!(up.of("fallback_keys", KEM).len(), 1, "{unused:?}");
        assert_eq!(up.of("fallback_keys", CURVE).len(), 1, "{unused:?}");
        assert!(up.body["one_time_keys"].as_object().unwrap().is_empty());
        upload_succeeds(&machine, &up, 50).await;
        assert_eq!(upload(&machine).await, None);
    }
}

/// The reviewer's in-flight probe, at the machine: the pair rotates, the
/// request carrying it is in flight, and a sync reporting a low count comes
/// before its response. Nothing is made until the response: the request
/// carried everything there was, so its response marks nothing unsent.
#[async_test]
async fn test_nothing_is_made_while_a_request_carrying_the_pair_is_in_flight() {
    let machine = published(None).await;
    sync(&machine, &counts(50, Some(50)), &[CURVE]).await;
    let r = upload(&machine).await.unwrap();
    assert_eq!(r.of("fallback_keys", KEM).len(), 1);
    sync(&machine, &counts(10, Some(10)), &[CURVE, KEM]).await;
    assert_eq!(upload(&machine).await.unwrap().body, r.body);
    let response = upload_keys::v3::Response::new(counts(10, Some(10)));
    machine
        .mark_request_as_sent(&r.id, &response)
        .await
        .unwrap();
    // Now the counts are acted on: both kinds, in one request.
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("one_time_keys", KEM).len(), 40);
    assert_eq!(up.of("one_time_keys", CURVE).len(), 40);
}

/// The reverse: a request carrying one-time keys only is in flight when a
/// sync reports the pair handed out. The pair is not replaced until the
/// response; then it is.
#[async_test]
async fn test_the_pair_is_not_replaced_while_a_request_carrying_one_time_keys_is_in_flight() {
    let machine = published(None).await;
    sync(&machine, &counts(50, Some(0)), &[CURVE, KEM]).await;
    let r = upload(&machine).await.unwrap();
    assert_eq!(r.of("one_time_keys", KEM).len(), 50);
    assert!(r.body["fallback_keys"].as_object().unwrap().is_empty());
    sync(&machine, &counts(50, Some(0)), &[]).await;
    assert_eq!(upload(&machine).await.unwrap().body, r.body);
    upload_succeeds(&machine, &r, 50).await;
    sync(&machine, &counts(50, Some(50)), &[]).await;
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("fallback_keys", KEM).len(), 1);
    assert_eq!(up.of("fallback_keys", CURVE).len(), 1);
}

/// Curve25519 keys in flight hold the prekeys back too, and the other way
/// round: one request at a time carries what was made.
#[async_test]
async fn test_curve25519_and_hybrid_keys_wait_for_each_other() {
    let machine = published(None).await;
    // Curve25519 one-time keys only.
    sync(&machine, &counts(0, Some(50)), &[CURVE, KEM]).await;
    let r = upload(&machine).await.unwrap();
    assert_eq!(r.of("one_time_keys", CURVE).len(), 50);
    assert!(r.of("one_time_keys", KEM).is_empty());
    sync(&machine, &counts(0, Some(0)), &[]).await;
    assert_eq!(upload(&machine).await.unwrap().body, r.body);
    upload_succeeds(&machine, &r, 0).await;
    // The response's count of 0 made ML-KEM one-time keys, and only those.
    let r = upload(&machine).await.unwrap();
    assert_eq!(r.of("one_time_keys", KEM).len(), 50);
    assert!(r.of("one_time_keys", CURVE).is_empty());
    sync(&machine, &counts(0, Some(0)), &[]).await;
    assert_eq!(upload(&machine).await.unwrap().body, r.body);
}

/// Sliding sync (MSC4186) after the ML-KEM supply was claimed empty: the
/// homeserver leaves out an algorithm with no keys, and a counts map that
/// gives the Curve25519 count says the missing one is zero.
#[async_test]
async fn test_sliding_sync_tops_up_a_supply_the_homeserver_leaves_out() {
    let machine = published(None).await;
    let c = counts(50, None);
    let unused: Vec<OneTimeKeyAlgorithm> = vec![CURVE.into(), KEM.into()];
    for _ in 0..3 {
        let changes = EncryptionSyncChanges {
            to_device_events: vec![],
            changed_devices: &DeviceLists::new(),
            one_time_keys_counts: &c,
            unused_fallback_keys: Some(&unused),
            next_batch_token: None,
        };
        let settings = DecryptionSettings {
            sender_device_trust_requirement: TrustRequirement::Untrusted,
        };
        machine
            .receive_sync_changes_msc4186(changes, &settings)
            .await
            .unwrap();
    }
    let up = upload(&machine).await.unwrap();
    assert_eq!(up.of("one_time_keys", KEM).len(), 50);
    assert!(up.of("one_time_keys", CURVE).is_empty());
    // With no counts at all, nothing is known and nothing is made.
    upload_succeeds(&machine, &up, 50).await;
    let none = BTreeMap::new();
    let changes = EncryptionSyncChanges {
        to_device_events: vec![],
        changed_devices: &DeviceLists::new(),
        one_time_keys_counts: &none,
        unused_fallback_keys: None,
        next_batch_token: None,
    };
    let settings = DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    };
    machine
        .receive_sync_changes_msc4186(changes, &settings)
        .await
        .unwrap();
    assert_eq!(upload(&machine).await, None);
}

/// An upstream-format account in a persistent store, loaded by two machines
/// one after the other (an app and its notification process): the first
/// saves the prekeys it made at load before it can upload them, so the
/// second finds the same ones instead of making its own.
#[async_test]
async fn test_an_upstream_format_account_is_saved_before_its_prekeys_can_be_uploaded() {
    let (user, device) = alice();
    let mut inner = vodozemac::olm::Account::new();
    inner.generate_fallback_key();
    inner.mark_keys_as_published();
    let pickle = json!({
        "user_id": user,
        "device_id": device,
        "pickle": inner.pickle(),
        "shared": true,
        "uploaded_signed_key_count": 50,
        "creation_local_time": 0,
        "fallback_key_creation_timestamp": 0,
    });
    let store = Arc::new(crate::upstream_format_store::UpstreamFormatStore::new(
        pickle.to_string(),
    ));
    let build = || async {
        OlmMachineBuilder::new(user, device)
            .with_crypto_store(store.clone())
            .build()
            .await
            .unwrap()
    };
    let first = build().await;
    assert_eq!(*store.saves.lock().unwrap(), 1);
    let first_upload = upload(&first).await.unwrap();
    let second = build().await;
    assert_eq!(
        *store.saves.lock().unwrap(),
        1,
        "loaded again, not adopted again"
    );
    let second_upload = upload(&second).await.unwrap();
    assert_eq!(first_upload.of("one_time_keys", KEM).len(), 50);
    assert_eq!(second_upload.body, first_upload.body);
}

/// The health report tells a pending upload from a stuck one, and shows a
/// rotation held back by the wait.
#[async_test]
async fn test_health_counts_reports_waiting_and_a_rotation_held_back() {
    let machine = published(None).await;
    sync(&machine, &counts(0, Some(0)), &[CURVE, KEM]).await;
    let health = machine.hybrid_prekey_health().await.unwrap();
    assert_eq!(
        (health.waiting_reports, health.rotation_held_back),
        (0, None)
    );
    assert!(health.waiting_for_upload);
    for n in 1..=3 {
        sync(&machine, &counts(0, Some(0)), &[]).await;
        let health = machine.hybrid_prekey_health().await.unwrap();
        assert_eq!(
            (health.waiting_reports, health.rotation_held_back),
            (n, Some(pqolm::RotationReason::Used))
        );
    }
    let up = upload(&machine).await.unwrap();
    upload_succeeds(&machine, &up, 50).await;
    let health = machine.hybrid_prekey_health().await.unwrap();
    assert_eq!(
        (health.waiting_reports, health.rotation_held_back),
        (0, None)
    );
}
