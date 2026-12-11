//! The responder: feature-on machines that accept hybrid first messages
//! through their sync, in one store write with the generation check. Two
//! SDK machines on both sides, real uploads and claims, the store failing
//! at each point of the write, two machines on one store without a lock,
//! and replays. Feature on only.

use std::{collections::BTreeMap, iter, sync::Arc};

use matrix_sdk_common::deserialized_responses::ProcessedToDeviceEvent;
use matrix_sdk_crypto::{
    Account, CollectStrategy, DecryptionSettings, EncryptionSettings, EncryptionSyncChanges,
    OlmMachine, OlmMachineBuilder, RoomEventDecryptionResult, TrustRequirement,
    store::{
        CryptoStore, IntoCryptoStore, MemoryStore,
        types::{Changes, PendingChanges},
    },
    types::{
        events::room::encrypted::EncryptedEvent,
        requests::{AnyOutgoingRequest, ToDeviceRequest},
    },
};
use matrix_sdk_sqlite::SqliteCryptoStore;
use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{
    DeviceId, MilliSecondsSinceUnixEpoch, OneTimeKeyAlgorithm, OwnedOneTimeKeyId, RoomId,
    TransactionId, UInt, UserId,
    api::client::{
        keys::{claim_keys::v3::Response as ClaimResponse, get_keys, upload_keys},
        to_device::send_event_to_device::v3::Response as ToDeviceResponse,
    },
    device_id,
    events::{AnyMessageLikeEventContent, room::message::RoomMessageEventContent},
    room_id,
    serde::Raw,
    user_id,
};
use serde_json::{Value, json};

use crate::{
    faulty_store::{Fault, FaultyStore, Then},
    trust,
};

const KEM: &str = pqolm::KEM_KEY_ALGORITHM;
const CURVE: &str = pqolm::SIGNED_CURVE25519;
/// (`LR`, `FB`): the reusable ML-KEM prekey, the fallback Curve25519 key.
pub(crate) const COMBINATIONS: [(bool, bool); 4] =
    [(false, false), (true, false), (false, true), (true, true)];

pub(crate) type Ids = (&'static UserId, &'static DeviceId);

pub(crate) fn alice_ids() -> Ids {
    (user_id!("@alice:localhost"), device_id!("ALICE"))
}

pub(crate) fn bob_ids() -> Ids {
    (user_id!("@bob:example.org"), device_id!("BOB"))
}

pub(crate) fn carol_ids() -> Ids {
    (user_id!("@carol:localhost"), device_id!("CAROL"))
}

pub(crate) fn dave_ids() -> Ids {
    (user_id!("@dave:localhost"), device_id!("DAVE"))
}

pub(crate) fn room() -> &'static RoomId {
    room_id!("!room:localhost")
}

pub(crate) fn untrusted() -> DecryptionSettings {
    DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    }
}

pub(crate) async fn open(ids: Ids, store: impl IntoCryptoStore) -> OlmMachine {
    OlmMachineBuilder::new(ids.0, ids.1)
        .with_crypto_store(store)
        .build()
        .await
        .unwrap()
}

/// A device after its first key upload, which the homeserver accepted: its
/// machine and what it uploaded.
pub(crate) struct Dev {
    pub(crate) ids: Ids,
    pub(crate) machine: OlmMachine,
    pub(crate) upload: Value,
    /// The `/keys/query` answer for its user's cross-signing identity and
    /// this device, signed by it.
    pub(crate) answer: Value,
}

impl Dev {
    pub(crate) async fn new(ids: Ids) -> Dev {
        Self::on(ids, MemoryStore::new()).await
    }

    pub(crate) async fn on(ids: Ids, store: impl IntoCryptoStore) -> Dev {
        let machine = open(ids, store).await;
        let upload = first_upload(&machine).await;
        let answer = trust::cross_sign(&machine).await;
        Dev {
            ids,
            machine,
            upload,
            answer,
        }
    }

    /// Another device of this one's user, on `store`, signed by this one's
    /// identity; it marks that identity verified, as after verifying it.
    pub(crate) async fn own(&self, ids: Ids, store: impl IntoCryptoStore) -> Dev {
        let dev = self.own_unverified(ids, store).await;
        let identity = dev.machine.get_identity(ids.0, None).await.unwrap().unwrap();
        identity.own().unwrap().verify().await.unwrap();
        dev
    }

    /// The same, before the new device verified its user's identity.
    pub(crate) async fn own_unverified(&self, ids: Ids, store: impl IntoCryptoStore) -> Dev {
        assert_eq!(ids.0, self.ids.0);
        let machine = open(ids, store).await;
        let upload = first_upload(&machine).await;
        let new = json!({ "device_keys": { ids.0: { ids.1: upload["device_keys"] } } });
        trust::learn(&self.machine, &trust::merge(&[&self.answer, &new])).await;
        let answer = trust::sign_own(&self.machine, &self.answer, ids.1).await;
        trust::learn(&machine, &answer).await;
        Dev {
            ids,
            machine,
            upload,
            answer,
        }
    }

    /// The `n`th uploaded key of `kind`: one-time, or the reusable one.
    fn key(&self, kind: &str, reusable: bool, n: usize) -> (String, Value) {
        let section = if reusable {
            "fallback_keys"
        } else {
            "one_time_keys"
        };
        let keys = self.upload[section].as_object().unwrap();
        let prefix = format!("{kind}:");
        let (id, key) = keys
            .iter()
            .filter(|(id, _)| id.starts_with(&prefix))
            .nth(n)
            .unwrap();
        (id.clone(), key.clone())
    }

    pub(crate) fn curve25519(&self) -> String {
        self.machine.identity_keys().curve25519.to_base64()
    }
}

pub(crate) async fn first_upload(machine: &OlmMachine) -> Value {
    let requests = machine.outgoing_requests().await.unwrap();
    let (id, body) = requests
        .into_iter()
        .find_map(|r| match r.request() {
            AnyOutgoingRequest::KeysUpload(u) => Some((
                r.request_id().to_owned(),
                json!({
                    "device_keys": u.device_keys,
                    "one_time_keys": u.one_time_keys,
                    "fallback_keys": u.fallback_keys,
                }),
            )),
            _ => None,
        })
        .unwrap();
    let fifty = UInt::new(50).unwrap();
    let counts = BTreeMap::from([
        (OneTimeKeyAlgorithm::SignedCurve25519, fifty),
        (KEM.into(), fifty),
    ]);
    machine
        .mark_request_as_sent(&id, &upload_keys::v3::Response::new(counts))
        .await
        .unwrap();
    body
}

/// `machine` learns the devices of `others`, all of one user (a key query
/// answer lists every device of a user it names), as from a key query.
pub(crate) async fn learn_all(machine: &OlmMachine, others: &[&Dev]) {
    let answers: Vec<&Value> = others.iter().map(|d| &d.answer).collect();
    let response: get_keys::v3::Response = ruma_response_from_json(&trust::merge(&answers));
    machine
        .mark_request_as_sent(&TransactionId::new(), &response)
        .await
        .unwrap();
}

pub(crate) async fn learn(machine: &OlmMachine, other: &Dev) {
    learn_all(machine, &[other]).await;
}

/// `a` and `b` learn each other's devices.
pub(crate) async fn introduce(a: &Dev, b: &Dev) {
    learn(&a.machine, b).await;
    learn(&b.machine, a).await;
}

/// `alice`'s session with `bob`, from `bob`'s uploaded keys of the
/// combination (`n` picks the one-time keys), claimed by calling
/// `get_missing_sessions` until it returns nothing.
pub(crate) async fn claim(alice: &Dev, bob: &Dev, combination: (bool, bool), n: usize) {
    let user = bob.ids.0;
    for _ in 0..2 {
        let Some(claim) = alice
            .machine
            .get_missing_sessions(iter::once(user))
            .await
            .unwrap()
        else {
            break;
        };
        answer(alice, bob, claim, combination, n).await;
    }
    assert!(
        alice
            .machine
            .get_missing_sessions(iter::once(user))
            .await
            .unwrap()
            .is_none()
    );
}

/// The homeserver's answer to `alice`'s `claim` for `bob`'s keys.
pub(crate) async fn answer(
    alice: &Dev,
    bob: &Dev,
    (id, request): (ruma::OwnedTransactionId, ruma::api::client::keys::claim_keys::v3::Request),
    (lr, fb): (bool, bool),
    n: usize,
) {
    let (user, device) = bob.ids;
    let (key_id, key) = match request.one_time_keys[user][device].as_str() {
        KEM => bob.key(KEM, lr, if lr { 0 } else { n }),
        _ => bob.key(CURVE, fb, if fb { 0 } else { n }),
    };
    let key_id = OwnedOneTimeKeyId::try_from(key_id.as_str()).unwrap();
    let key = Raw::from_json(serde_json::value::to_raw_value(&key).unwrap());
    let keys = BTreeMap::from([(key_id, key)]);
    let answer = ClaimResponse::new(BTreeMap::from([(
        user.to_owned(),
        BTreeMap::from([(device.to_owned(), keys)]),
    )]));
    alice
        .machine
        .mark_request_as_sent(&id, &answer)
        .await
        .unwrap();
}

/// The to-device event `from` sends `to`: `event_type` with `content`.
pub(crate) async fn send(from: &Dev, to: &Dev, event_type: &str, content: Value) -> Value {
    let (user, device) = to.ids;
    let device = from
        .machine
        .get_device(user, device, None)
        .await
        .unwrap()
        .unwrap();
    let raw = device
        .encrypt_event_raw(event_type, &content, CollectStrategy::AllDevices)
        .await
        .unwrap();
    event(from, raw.json().get())
}

pub(crate) fn event(from: &Dev, content: &str) -> Value {
    let content: Value = serde_json::from_str(content).unwrap();
    json!({ "sender": from.ids.0, "type": "m.room.encrypted", "content": content })
}

/// `from` shares its room key for `room()` with `to`: the one event for `to`.
pub(crate) async fn share(from: &Dev, to: &Dev) -> Value {
    let settings = EncryptionSettings::default();
    let requests = from
        .machine
        .share_room_key(room(), iter::once(to.ids.0), settings)
        .await
        .unwrap();
    let mut events = vec![];
    for r in requests {
        let r: &ToDeviceRequest = &r;
        if r.event_type.to_string() == "m.room.encrypted" {
            let contents = r
                .messages
                .get(to.ids.0)
                .into_iter()
                .flat_map(|d| d.values());
            events.extend(contents.map(|c| event(from, c.json().get())));
        }
        from.machine
            .mark_request_as_sent(&r.txn_id, &ToDeviceResponse::new())
            .await
            .unwrap();
    }
    assert_eq!(events.len(), 1, "one room key for the device");
    events.pop().unwrap()
}

/// A room message from `from`, encrypted with its room key.
pub(crate) async fn room_message(from: &Dev, body: &str) -> Raw<EncryptedEvent> {
    let content =
        AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent::text_plain(body));
    let encrypted = from
        .machine
        .encrypt_room_event(room(), content)
        .await
        .unwrap();
    serde_json::from_value(json!({
        "event_id": "$event:localhost",
        "origin_server_ts": MilliSecondsSinceUnixEpoch::now(),
        "sender": from.ids.0,
        "type": "m.room.encrypted",
        "content": encrypted.content.deserialize_as_unchecked::<Value>().unwrap(),
    }))
    .unwrap()
}

pub(crate) async fn reads(machine: &OlmMachine, event: &Raw<EncryptedEvent>, body: &str) -> bool {
    match machine
        .try_decrypt_room_event(event, room(), &untrusted())
        .await
        .unwrap()
    {
        RoomEventDecryptionResult::Decrypted(d) => {
            d.event.get_field::<Value>("content").unwrap().unwrap()["body"] == body
        }
        RoomEventDecryptionResult::UnableToDecrypt(_) => false,
    }
}

pub(crate) fn changes(events: &[Value]) -> EncryptionSyncChanges<'static> {
    EncryptionSyncChanges {
        to_device_events: events
            .iter()
            .map(|e| serde_json::from_value(e.clone()).unwrap())
            .collect(),
        changed_devices: Box::leak(Box::default()),
        one_time_keys_counts: Box::leak(Box::default()),
        unused_fallback_keys: None,
        next_batch_token: None,
    }
}

/// One sync of `machine` carrying `events`: what each came out as.
pub(crate) async fn sync(machine: &OlmMachine, events: &[Value]) -> Vec<String> {
    kinds(
        &machine
            .receive_sync_changes(changes(events), &untrusted())
            .await
            .unwrap()
            .0,
    )
}

/// Each processed event: its type once decrypted, else what it is.
fn kinds(events: &[ProcessedToDeviceEvent]) -> Vec<String> {
    let kind = |e: &ProcessedToDeviceEvent| match e {
        ProcessedToDeviceEvent::Decrypted { raw, .. } => raw.get_field("type").unwrap().unwrap(),
        ProcessedToDeviceEvent::UnableToDecrypt { .. } => "utd".to_owned(),
        ProcessedToDeviceEvent::PlainText(_) => "plain".to_owned(),
        ProcessedToDeviceEvent::Invalid(_) => "invalid".to_owned(),
    };
    events.iter().map(kind).collect()
}

async fn stored<S: CryptoStore>(store: &S) -> Account
where
    S::Error: std::fmt::Debug,
{
    store.load_account().await.unwrap().unwrap()
}

async fn generation<S: CryptoStore>(store: &S) -> u64
where
    S::Error: std::fmt::Debug,
{
    stored(store).await.hybrid_prekeys().generation()
}

pub(crate) async fn sessions<S: CryptoStore>(store: &S, with: &Dev) -> usize
where
    S::Error: std::fmt::Debug,
{
    store
        .get_sessions(&with.curve25519())
        .await
        .unwrap()
        .map_or(0, |s| s.len())
}

/// Whether the stored prekeys still hold the one-time ML-KEM prekey `id`.
async fn holds_one_time_prekey<S: CryptoStore>(store: &S, id: &str) -> bool
where
    S::Error: std::fmt::Debug,
{
    let pickle = stored(store).await.pickle();
    let account = vodozemac::olm::Account::from_pickle(pickle.pickle);
    let prekeys = pickle.hybrid_prekeys.unwrap();
    let mut prekeys: pqolm::PrekeyStore =
        pqolm::PrekeyStore::from_pickle(prekeys, &account).unwrap();
    prekeys
        .remove_one_time_prekey(id.split_once(':').map_or(id, |(_, id)| id))
        .unwrap()
}

/// Alice and Bob (on `store`) know each other, and Alice holds a session
/// with Bob of the combination.
pub(crate) async fn pair(store: impl IntoCryptoStore, combination: (bool, bool), n: usize) -> (Dev, Dev) {
    let bob = Dev::on(bob_ids(), store).await;
    let alice = Dev::new(alice_ids()).await;
    introduce(&alice, &bob).await;
    claim(&alice, &bob, combination, n).await;
    (alice, bob)
}

// ---- a first message through the sync ---------------------------------------------

#[async_test]
async fn test_a_first_message_is_accepted_in_all_four_flag_combinations_and_the_session_works() {
    for (n, combination) in COMBINATIONS.into_iter().enumerate() {
        let store = Arc::new(MemoryStore::new());
        let (alice, bob) = pair(store.clone(), combination, n).await;
        let key = share(&alice, &bob).await;
        assert_eq!(key["content"]["algorithm"], pqolm::ALGORITHM);
        assert!(key["content"].get("x.kem").is_some());

        let before = generation(&*store).await;
        assert_eq!(
            sync(&bob.machine, &[key]).await,
            ["m.room_key"],
            "{combination:?}"
        );
        assert_eq!(generation(&*store).await, before + 1, "one write");
        let found = store
            .get_sessions(&alice.curve25519())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.len(), 1);
        let record = found[0].hybrid_record().expect("a hybrid session");
        assert_eq!(record.role, pqolm::Role::Responder);
        assert_eq!(
            (record.kem_last_resort, record.one_time_fallback),
            combination
        );

        // The stock room key it carried opens Alice's room messages.
        let message = room_message(&alice, "over a hybrid session").await;
        assert!(reads(&bob.machine, &message, "over a hybrid session").await);

        // Bob's reply; after it, what Alice sends carries no `x.kem`.
        let reply = send(&bob, &alice, "org.example.reply", json!({ "n": n })).await;
        assert!(reply["content"].get("x.kem").is_none());
        assert_eq!(sync(&alice.machine, &[reply]).await, ["org.example.reply"]);
        let next = send(&alice, &bob, "org.example.next", json!({})).await;
        assert!(
            next["content"].get("x.kem").is_none(),
            "x.kem is dropped after a reply"
        );
        assert_eq!(sync(&bob.machine, &[next]).await, ["org.example.next"]);
    }
}

#[async_test]
async fn test_first_messages_of_one_sync_share_one_write_and_later_ones_wait_for_it() {
    let store = Arc::new(MemoryStore::new());
    let (alice, bob) = pair(store.clone(), (false, false), 0).await;
    let carol = Dev::new(carol_ids()).await;
    introduce(&carol, &bob).await;
    claim(&carol, &bob, (false, false), 1).await;

    // Alice's first and second message are both pre-key messages of the
    // same new session; Carol's room key comes between them.
    let a1 = send(&alice, &bob, "org.example.first", json!({})).await;
    let a2 = send(&alice, &bob, "org.example.second", json!({})).await;
    assert!(a2["content"].get("x.kem").is_some());
    let c1 = share(&carol, &bob).await;
    let before = generation(&*store).await;
    let out = sync(&bob.machine, &[a1, c1, a2]).await;
    // In the order they came: Alice's two after the write that accepted
    // her session committed, Carol's room key in that write.
    assert_eq!(
        out,
        ["org.example.first", "m.room_key", "org.example.second"]
    );
    assert_eq!(sessions(&*store, &alice).await, 1);
    assert_eq!(sessions(&*store, &carol).await, 1);
    // One write accepted both first messages and kept Alice's first content
    // and her second message; one forgot that content once handled; one is
    // the second pass's, for the message that waited.
    assert_eq!(generation(&*store).await, before + 3);
}

// ---- replays ----------------------------------------------------------------------

#[async_test]
async fn test_a_repeated_first_message_is_refused_later_after_a_restart_and_in_the_same_sync() {
    for (n, combination) in [(false, false), (true, false)].into_iter().enumerate() {
        let store = Arc::new(MemoryStore::new());
        let (alice, bob) = pair(store.clone(), combination, n).await;
        let key = share(&alice, &bob).await;
        // Twice in one sync: the second waits for the write, then fails.
        assert_eq!(
            sync(&bob.machine, &[key.clone(), key.clone()]).await,
            ["m.room_key", "utd"]
        );
        // In a later sync, and on a restarted machine.
        assert_eq!(sync(&bob.machine, &[key.clone()]).await, ["utd"]);
        let restarted = open(bob_ids(), store.clone()).await;
        assert_eq!(sync(&restarted, &[key]).await, ["utd"]);
        assert_eq!(sessions(&*store, &alice).await, 1, "{combination:?}");
    }
}

/// A copy of `store`'s account and devices without its sessions or message
/// hashes: what refuses a repeat then is the stored prekey state alone.
async fn without_sessions(store: &MemoryStore, devices: &[&Dev]) -> Arc<MemoryStore> {
    let copy = Arc::new(MemoryStore::new());
    let account = stored(store).await;
    let own = matrix_sdk_crypto::DeviceData::from_account(&account);
    let mut new = vec![own];
    for d in devices {
        let keys = serde_json::from_value(d.upload["device_keys"].clone()).unwrap();
        new.push(matrix_sdk_crypto::DeviceData::try_from(&keys).unwrap());
    }
    let devices = matrix_sdk_crypto::store::types::DeviceChanges {
        new,
        ..Default::default()
    };
    copy.save_changes(Changes {
        devices,
        ..Default::default()
    })
    .await
    .unwrap();
    copy.save_pending_changes(PendingChanges {
        account: Some(account),
    })
    .await
    .unwrap();
    copy
}

#[async_test]
async fn test_the_stored_prekeys_refuse_a_repeat_where_the_session_is_gone() {
    // `LR` = 0: the one-time prekey is spent; `LR` = 1: the replay record.
    for (n, combination) in [(false, false), (true, false), (false, true), (true, true)]
        .into_iter()
        .enumerate()
    {
        let store = Arc::new(MemoryStore::new());
        let (alice, bob) = pair(store.clone(), combination, n).await;
        let key = share(&alice, &bob).await;
        assert_eq!(sync(&bob.machine, &[key.clone()]).await, ["m.room_key"]);
        let kem_id = key["content"]["x.kem"]["key_id"]
            .as_str()
            .unwrap()
            .to_owned();
        if combination.0 {
            let prekeys = stored(&*store).await;
            assert_eq!(prekeys.hybrid_prekeys().replay_record_len(&kem_id), 1);
        }
        let copy = without_sessions(&store, &[&alice]).await;
        let fresh = open(bob_ids(), copy.clone()).await;
        // Alice trusted (SPEC 1), so that the prekeys are what refuse it.
        trust::learn(&fresh, &alice.answer).await;
        assert_eq!(sync(&fresh, &[key]).await, ["utd"], "{combination:?}");
        assert_eq!(sessions(&*copy, &alice).await, 0);
    }
}

#[async_test]
async fn test_a_first_message_failing_its_tag_spends_nothing_and_does_not_poison_the_write() {
    let store = Arc::new(MemoryStore::new());
    let bob = Dev::on(bob_ids(), store.clone()).await;
    let mut senders = vec![];
    for (n, ids) in [alice_ids(), carol_ids(), dave_ids()]
        .into_iter()
        .enumerate()
    {
        let dev = Dev::new(ids).await;
        introduce(&dev, &bob).await;
        claim(&dev, &bob, (false, false), n).await;
        senders.push(dev);
    }
    let keys = [
        share(&senders[0], &bob).await,
        share(&senders[1], &bob).await,
        share(&senders[2], &bob).await,
    ];
    // Carol's `CT` altered in its last byte: the tag fails (9.10).
    let mut altered = keys[1].clone();
    let ct = altered["content"]["x.kem"]["ciphertext"].as_str().unwrap();
    let mut bytes = vodozemac::base64_decode(ct).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    altered["content"]["x.kem"]["ciphertext"] = vodozemac::base64_encode(bytes).into();
    let before = generation(&*store).await;
    let out = sync(&bob.machine, &[keys[0].clone(), altered, keys[2].clone()]).await;
    assert_eq!(out, ["m.room_key", "utd", "m.room_key"]);
    assert_eq!(generation(&*store).await, before + 1, "one write for both");
    assert_eq!(sessions(&*store, &senders[1]).await, 0);
    // Nothing of Carol's was spent: her message, as sent, is accepted.
    assert_eq!(sync(&bob.machine, &[keys[1].clone()]).await, ["m.room_key"]);
}

/// Section 10's responder rows, each through the sync: the content names
/// another recipient; the pre-key message's identity key is not the
/// sender's device's (9.2); an unknown `kid` (9.3); no `x.kem`; `CT` of the
/// wrong length. (An altered `CT` failing the tag, 9.10, is the test above;
/// a repeat, the replay tests below.) Each comes out undecryptable and
/// alike, answers nothing, spends nothing and makes no session: Alice's
/// and Carol's messages as sent are accepted afterwards.
#[async_test]
async fn test_every_refused_first_message_is_undecryptable_answers_nothing_and_spends_nothing() {
    let store = Arc::new(MemoryStore::new());
    let bob = Dev::on(bob_ids(), store.clone()).await;
    let alice = Dev::new(alice_ids()).await;
    let carol = Dev::new(carol_ids()).await;
    introduce(&alice, &bob).await;
    introduce(&carol, &bob).await;
    claim(&alice, &bob, (false, false), 0).await;
    claim(&carol, &bob, (false, false), 1).await;
    let key = share(&alice, &bob).await;
    let carols = share(&carol, &bob).await;
    let kid = key["content"]["x.kem"]["key_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut cases: Vec<(&str, Value)> = vec![];
    let mut other_recipient = key.clone();
    let message = other_recipient["content"]["ciphertext"][bob.curve25519()].take();
    other_recipient["content"]["ciphertext"] = json!({ alice.curve25519(): message });
    cases.push(("another recipient", other_recipient));
    // Carol's message, presented as Alice's: Alice's device is found by
    // the sender key, and the pre-key message's identity key is Carol's.
    let mut not_the_device = carols.clone();
    not_the_device["sender"] = json!(alice.ids.0);
    not_the_device["content"]["sender_key"] = json!(alice.curve25519());
    cases.push(("identity key not the device's", not_the_device));
    let mut unknown_kid = key.clone();
    unknown_kid["content"]["x.kem"]["key_id"] = json!("AAAAAAAAAAA");
    cases.push(("unknown kid", unknown_kid));
    let mut no_kem = key.clone();
    no_kem["content"].as_object_mut().unwrap().remove("x.kem");
    cases.push(("no x.kem", no_kem));
    let mut short_ct = key.clone();
    let ct = short_ct["content"]["x.kem"]["ciphertext"].as_str().unwrap();
    let mut bytes = vodozemac::base64_decode(ct).unwrap();
    bytes.pop();
    short_ct["content"]["x.kem"]["ciphertext"] = vodozemac::base64_encode(bytes).into();
    cases.push(("CT one byte short", short_ct));

    for (case, event) in cases {
        let out = sync(&bob.machine, &[event]).await;
        assert!(
            matches!(&out[..], [k] if k == "utd" || k == "invalid"),
            "{case}: {out:?}"
        );
        let replies = bob.machine.outgoing_requests().await.unwrap();
        let replied = replies
            .iter()
            .any(|r| matches!(r.request(), AnyOutgoingRequest::ToDeviceRequest(_)));
        assert!(!replied, "{case}: nothing is sent back");
        assert_eq!(sessions(&*store, &alice).await, 0, "{case}");
        assert_eq!(sessions(&*store, &carol).await, 0, "{case}");
        assert!(
            holds_one_time_prekey(&*store, &kid).await,
            "{case}: nothing spent"
        );
    }
    assert_eq!(
        sync(&bob.machine, &[key, carols]).await,
        ["m.room_key", "m.room_key"]
    );
}

// ---- a sender the store does not know yet -----------------------------------------

#[async_test]
async fn test_a_first_message_from_an_unknown_device_waits_for_its_keys() {
    let bob = Dev::new(bob_ids()).await;
    let alice = Dev::new(alice_ids()).await;
    learn(&alice.machine, &bob).await;
    claim(&alice, &bob, (false, false), 0).await;
    let key = share(&alice, &bob).await;
    // Held: nothing comes out, and Alice's devices are asked for.
    assert!(sync(&bob.machine, &[key]).await.is_empty());
    let queries = bob.machine.outgoing_requests().await.unwrap();
    let asked = queries.iter().any(|r| match r.request() {
        AnyOutgoingRequest::KeysQuery(q) => q.device_keys.contains_key(alice.ids.0),
        _ => false,
    });
    assert!(asked, "the sender's devices are queried");
    // Once they are known, the next sync processes it.
    learn(&bob.machine, &alice).await;
    assert_eq!(sync(&bob.machine, &[]).await, ["m.room_key"]);
    assert!(sync(&bob.machine, &[]).await.is_empty(), "once");
}

// ---- no room key requested or forwarded ----------------------------------------------

/// A room key request an older build stored and never sent is not sent with
/// the feature; a stored secret request still is.
#[async_test]
async fn test_a_room_key_request_left_unsent_by_an_older_build_is_not_sent() {
    let bob = Dev::new(bob_ids()).await;
    let stored = |id: &str, info: Value| {
        let request = json!({"request_recipient": bob_ids().0, "request_id": id, "info": info, "sent_out": false});
        serde_json::from_value(request).unwrap()
    };
    let key = json!({"KeyRequest": {"algorithm": "m.megolm.v1.aes-sha2", "room_id": room(),
        "sender_key": bob.curve25519(), "session_id": "SESSIONID"}});
    let secret = json!({"SecretRequest": "m.cross_signing.self_signing"});
    let mut changes = Changes::default();
    changes.key_requests = vec![stored("OLDKEY", key), stored("OLDSECRET", secret)];
    bob.machine.store().save_changes(changes).await.unwrap();
    let sent: Vec<_> = (bob.machine.outgoing_requests().await.unwrap().iter())
        .filter_map(|r| match r.request() {
            AnyOutgoingRequest::ToDeviceRequest(t) => Some(t.event_type.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(sent, ["m.secret.request"]);
}

/// SPEC 12 lets history reach a new device only from our own devices over
/// hybrid sessions, and does not require it; a forwarded key carries no
/// record of the session it came over, so none is accepted (README item
/// 29's decision). Our own second device, verified and with a hybrid
/// session from our first, neither asks for a room key nor takes one
/// forwarded, under either room algorithm's name.
#[async_test]
async fn test_no_room_key_is_requested_or_accepted_forwarded_between_own_devices() {
    let first = Dev::new(alice_ids()).await;
    let second = first.own((alice_ids().0, device_id!("ALICE2")), MemoryStore::new()).await;
    let bob = Dev::new(bob_ids()).await;
    for alice in [&first, &second] {
        learn_all(&alice.machine, &[&first, &second]).await;
        learn(&alice.machine, &bob).await;
    }
    learn_all(&bob.machine, &[&first, &second]).await;
    learn(&bob.machine, &first).await;
    claim(&bob, &first, (false, false), 0).await;
    assert_eq!(
        sync(&first.machine, &[share(&bob, &first).await]).await,
        ["m.room_key"]
    );
    let message = room_message(&bob, "forwarded").await;
    assert!(reads(&first.machine, &message, "forwarded").await);
    assert!(!reads(&second.machine, &message, "forwarded").await);

    // No request for it, nor for the same event under the stock name.
    let asked = second.machine.request_room_key(&message, room()).await;
    assert!(asked.is_err(), "no room key request for a hybrid room event");
    let mut stock = message.deserialize_as_unchecked::<Value>().unwrap();
    stock["content"]["algorithm"] = "m.megolm.v1.aes-sha2".into();
    let stock: Raw<EncryptedEvent> = serde_json::from_value(stock).unwrap();
    let asked = second.machine.request_room_key(&stock, room()).await;
    assert!(asked.is_err(), "nor for a stock-labelled one");

    // A forward over a hybrid session from our own verified device: the
    // event is decrypted, and its key is not taken.
    claim(&first, &second, (false, false), 0).await;
    let content = message.deserialize_as_unchecked::<Value>().unwrap()["content"].clone();
    let session_id = content["session_id"].as_str().unwrap();
    let session = first
        .machine
        .store()
        .get_inbound_group_session(room(), session_id)
        .await
        .unwrap()
        .unwrap();
    let export = serde_json::to_value(session.export().await).unwrap();
    for algorithm in ["m.megolm.v1.aes-sha2", pqolm::ROOM_ALGORITHM] {
        let forward = json!({
            "algorithm": algorithm,
            "room_id": room(),
            "sender_key": export["sender_key"],
            "session_id": session_id,
            "session_key": export["session_key"],
            "sender_claimed_ed25519_key": export["sender_claimed_keys"]["ed25519"],
            "forwarding_curve25519_key_chain": [],
        });
        let event = send(&first, &second, "m.forwarded_room_key", forward).await;
        assert!(event["content"]["algorithm"] == pqolm::ALGORITHM);
        assert_eq!(sync(&second.machine, &[event]).await, ["m.forwarded_room_key"]);
        assert!(!reads(&second.machine, &message, "forwarded").await, "{algorithm}");
    }

    // Nor served: our own verified device's request, with a hybrid session
    // to it, gets nothing, for the hybrid room session or for a stock one
    // (as an older store or a libolm migration leaves).
    let group = vodozemac::megolm::GroupSession::new(Default::default());
    let keys = bob.machine.identity_keys();
    let stock = matrix_sdk_crypto::olm::InboundGroupSession::new(
        keys.curve25519,
        keys.ed25519,
        room(),
        &group.session_key(),
        matrix_sdk_crypto::olm::SenderData::unknown(),
        None,
        matrix_sdk_crypto::types::EventEncryptionAlgorithm::MegolmV1AesSha2,
        None,
        false,
    )
    .unwrap();
    let changes = Changes {
        inbound_group_sessions: vec![stock],
        ..Default::default()
    };
    first.machine.store().save_changes(changes).await.unwrap();
    for request in first.machine.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::ToDeviceRequest(_) = request.request() {
            let sent = ToDeviceResponse::new();
            first.machine.mark_request_as_sent(request.request_id(), &sent).await.unwrap();
        }
    }
    for (n, wanted) in [session_id.to_owned(), group.session_id()].into_iter().enumerate() {
        let request = json!({
            "sender": alice_ids().0,
            "type": "m.room_key_request",
            "content": {
                "action": "request",
                "requesting_device_id": second.ids.1,
                "request_id": format!("request-{n}"),
                "body": {
                    "algorithm": "m.megolm.v1.aes-sha2",
                    "room_id": room(),
                    "sender_key": bob.curve25519(),
                    "session_id": wanted,
                },
            },
        });
        sync(&first.machine, &[request]).await;
        let requests = first.machine.outgoing_requests().await.unwrap();
        let answered = requests
            .iter()
            .any(|r| matches!(r.request(), AnyOutgoingRequest::ToDeviceRequest(_)));
        assert!(!answered, "nothing sent for request {n}");
    }
}

// ---- the store failing at each point of the sync's write --------------------------

/// The store failing the sync's write before it, every time or once, and
/// after it, on three fresh stores of a kind.
async fn crash_cases<S>([first, second, third]: [S; 3])
where
    S: CryptoStore + 'static,
    S::Error: Into<matrix_sdk_crypto::store::CryptoStoreError> + std::fmt::Debug,
{
    // Before the write, once: nothing was written, and the sync runs once
    // more and is accepted.
    let store = Arc::new(FaultyStore::new(first));
    let (alice, bob) = pair(store.clone(), (false, false), 0).await;
    let key = share(&alice, &bob).await;
    let before = generation(&*store).await;
    store.fail(Fault::Before, 1);
    assert_eq!(sync(&bob.machine, &[key.clone()]).await, ["m.room_key"]);
    assert_eq!(generation(&*store).await, before + 1);
    assert_eq!(sessions(&*store, &alice).await, 1);
    assert_eq!(sync(&bob.machine, &[key]).await, ["utd"], "and once only");

    // Before the write, every time: the sync fails, nothing is written or
    // released; when the store works again, the message is accepted.
    let store = Arc::new(FaultyStore::new(second));
    let (alice, bob) = pair(store.clone(), (true, true), 0).await;
    let key = share(&alice, &bob).await;
    let before = generation(&*store).await;
    store.fail(Fault::Before, 3);
    assert!(
        bob.machine
            .receive_sync_changes(changes(&[key.clone()]), &untrusted())
            .await
            .is_err()
    );
    assert_eq!(generation(&*store).await, before);
    assert_eq!(sessions(&*store, &alice).await, 0);
    assert_eq!(sync(&bob.machine, &[key]).await, ["m.room_key"]);

    // After the write, before memory learned of it: the write is found in
    // the store, so the sync is not run again, and it is released once.
    let store = Arc::new(FaultyStore::new(third));
    let (alice, bob) = pair(store.clone(), (false, true), 0).await;
    let key = share(&alice, &bob).await;
    let before = generation(&*store).await;
    store.fail(Fault::After, 1);
    assert_eq!(sync(&bob.machine, &[key.clone()]).await, ["m.room_key"]);
    assert_eq!(generation(&*store).await, before + 1, "written once");
    assert_eq!(sessions(&*store, &alice).await, 1);
    assert_eq!(sync(&bob.machine, &[key]).await, ["utd"]);
}

#[async_test]
async fn test_a_failing_store_write_never_spends_twice_or_releases_unwritten_memory() {
    crash_cases([MemoryStore::new(), MemoryStore::new(), MemoryStore::new()]).await;
}

/// A SQLite store in a directory removed when the guard is dropped.
async fn sqlite() -> (tempfile::TempDir, SqliteCryptoStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteCryptoStore::open(dir.path(), None).await.unwrap();
    (dir, store)
}

#[async_test]
async fn test_a_failing_store_write_never_spends_twice_or_releases_unwritten_memory_on_sqlite() {
    let ((_a, first), (_b, second), (_c, third)) = (sqlite().await, sqlite().await, sqlite().await);
    crash_cases([first, second, third]).await;
}

// ---- two machines on one store, without a lock ------------------------------------

/// Two machines of Bob's device on one store, with no lock between them:
/// two processes of one device.
async fn two_machines<S>(store: Arc<S>)
where
    S: CryptoStore + 'static,
    S::Error: std::fmt::Debug,
{
    let bob = Dev::on(bob_ids(), store.clone()).await;
    let other = open(bob_ids(), store.clone()).await;
    let alice = Dev::new(alice_ids()).await;
    let carol = Dev::new(carol_ids()).await;
    for x in [&alice, &carol] {
        introduce(x, &bob).await;
    }
    claim(&alice, &bob, (false, false), 0).await;
    claim(&carol, &bob, (false, false), 1).await;
    let from_alice = share(&alice, &bob).await;
    let from_carol = share(&carol, &bob).await;
    let alice_prekey = from_alice["content"]["x.kem"]["key_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Both hold the account in memory; the second wrote it last.
    assert!(sync(&bob.machine, &[]).await.is_empty());
    assert!(sync(&other, &[]).await.is_empty());

    // The same first message to both: accepted once. The first machine's
    // memory is behind the store: its write loses the compare-and-swap, it
    // reloads and runs the sync once more.
    assert_eq!(
        sync(&bob.machine, &[from_alice.clone()]).await,
        ["m.room_key"]
    );
    assert_eq!(sync(&other, &[from_alice]).await, ["utd"]);
    assert_eq!(sessions(&*store, &alice).await, 1);

    // A different one to the second machine, now behind the store in turn:
    // the same, and Alice's spent prekey stays spent.
    assert_eq!(sync(&other, &[from_carol]).await, ["m.room_key"]);
    assert_eq!(sessions(&*store, &carol).await, 1);
    assert!(!holds_one_time_prekey(&*store, &alice_prekey).await);
    // And the first machine, now behind, carries on the same way.
    assert!(sync(&bob.machine, &[]).await.is_empty());
}

#[async_test]
async fn test_two_machines_on_one_memory_store_accept_each_first_message_once() {
    two_machines(Arc::new(MemoryStore::new())).await;
}

#[async_test]
async fn test_two_machines_on_one_sqlite_store_accept_each_first_message_once() {
    let (_dir, store) = sqlite().await;
    two_machines(Arc::new(store)).await;
}

// ---- the compare-and-swap of each store -------------------------------------------

async fn compare_and_swap<S>(store: S)
where
    S: CryptoStore,
    S::Error: std::fmt::Debug,
{
    let (user, device) = bob_ids();
    let account = Account::with_device_id(user, device);
    store
        .save_pending_changes(PendingChanges {
            account: Some(account),
        })
        .await
        .unwrap();
    let one = store.load_account().await.unwrap().unwrap();
    let two = store.load_account().await.unwrap().unwrap();
    store
        .save_pending_changes(PendingChanges { account: Some(one) })
        .await
        .unwrap();
    assert_eq!(generation(&store).await, 2);
    // A write prepared from the generation the other one replaced.
    let stale = Changes {
        account: Some(two.deep_clone()),
        next_batch_token: Some("written with the stale account".to_owned()),
        ..Default::default()
    };
    assert!(store.save_changes(stale).await.is_err());
    assert_eq!(
        store.next_batch_token().await.unwrap(),
        None,
        "nothing of it is written"
    );
    assert!(
        store
            .save_pending_changes(PendingChanges { account: Some(two) })
            .await
            .is_err()
    );
    assert_eq!(generation(&store).await, 2);
    // Reloaded, it writes.
    let fresh = store.load_account().await.unwrap().unwrap();
    let changes = Changes {
        account: Some(fresh),
        next_batch_token: Some("written".to_owned()),
        ..Default::default()
    };
    store.save_changes(changes).await.unwrap();
    assert_eq!(
        store.next_batch_token().await.unwrap().as_deref(),
        Some("written")
    );
    assert_eq!(generation(&store).await, 3);
}

#[async_test]
async fn test_the_memory_store_refuses_a_write_of_a_replaced_generation() {
    compare_and_swap(MemoryStore::new()).await;
}

#[async_test]
async fn test_the_sqlite_store_refuses_a_write_of_a_replaced_generation() {
    let (_dir, store) = sqlite().await;
    compare_and_swap(store).await;
}

// ---- what a first message carries, through every point of the sync ---------------

/// Alice's second device, verified, asks her first for its missing
/// cross-signing keys; the first has no session with it, claims the pair,
/// and sends an event of the application's and the self-signing key: both
/// pre-key messages of one new hybrid session, each kept until handled (a
/// room key in a first message is handled in the write that accepts it,
/// and is not kept). The second device's machine runs on `store`.
struct OwnDevices {
    first: Dev,
    second: Dev,
    /// The application's event, then the secret.
    events: [Value; 2],
}

async fn own_devices<S>(store: Arc<FaultyStore<S>>) -> OwnDevices
where
    S: CryptoStore + 'static,
    S::Error: Into<matrix_sdk_crypto::store::CryptoStoreError> + std::fmt::Debug,
{
    let first = Dev::new(alice_ids()).await;
    let second = first.own((alice_ids().0, device_id!("ALICE2")), store).await;
    for alice in [&first, &second] {
        learn_all(&alice.machine, &[&first, &second]).await;
    }
    assert!(
        second
            .machine
            .query_missing_secrets_from_other_sessions()
            .await
            .unwrap()
    );
    let mut asked = None;
    for request in second.machine.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::ToDeviceRequest(r) = request.request() {
            let contents = r.messages.get(alice_ids().0).into_iter().flat_map(|m| m.values());
            for content in contents {
                let content: Value = serde_json::from_str(content.json().get()).unwrap();
                if content["name"] == "m.cross_signing.self_signing" {
                    asked = Some(content["request_id"].as_str().unwrap().to_owned());
                }
            }
        }
        let response = ToDeviceResponse::new();
        second
            .machine
            .mark_request_as_sent(request.request_id(), &response)
            .await
            .unwrap();
    }
    let asked = asked.expect("a request for the self-signing key");
    claim(&first, &second, (false, false), 0).await;
    let key = send(&first, &second, "org.example.kept", json!({})).await;
    let keys = first.machine.export_cross_signing_keys().await.unwrap().unwrap();
    let secret = json!({ "request_id": asked, "secret": keys.self_signing_key.clone().unwrap() });
    let secret = send(&first, &second, "m.secret.send", secret).await;
    for e in [&key, &secret] {
        assert!(
            e["content"].get("x.kem").is_some(),
            "pre-key messages of a new session"
        );
    }
    OwnDevices {
        first,
        second,
        events: [key, secret],
    }
}

/// Whether the second device took the secret: it holds the self-signing
/// key.
async fn has_secret(machine: &OlmMachine) -> bool {
    machine.cross_signing_status().await.has_self_signing
}

/// Drives `sync` until the store stops the process, then drops it.
async fn until_crash<S>(store: &FaultyStore<S>, sync: impl Future) {
    tokio::select! {
        _ = sync => panic!("the sync returned; the process was to stop first"),
        _ = store.crashed.notified() => {}
    }
}

const BOTH: [&str; 2] = ["org.example.kept", "m.secret.send"];

async fn carried<S>(new: impl AsyncFn() -> S)
where
    S: CryptoStore + 'static,
    S::Error: Into<matrix_sdk_crypto::store::CryptoStoreError> + std::fmt::Debug,
{
    let restart =
        |store: &Arc<FaultyStore<S>>| open((alice_ids().0, device_id!("ALICE2")), store.clone());

    // As it should go: the event is handled once its session is stored,
    // the secret on that session in the pass after.
    let store = Arc::new(FaultyStore::new(new().await));
    let own = own_devices(store.clone()).await;
    assert_eq!(sync(&own.second.machine, &own.events).await, BOTH);
    assert!(has_secret(&own.second.machine).await);
    let _ = own.first;

    // Another writer stores the account between the write that accepted the
    // session (and kept both) and the one that forgets the handled event:
    // that one is refused, and reloads; nothing is lost.
    let store = Arc::new(FaultyStore::new(new().await));
    let own = own_devices(store.clone()).await;
    store.then(Then::Interlope, 0);
    assert_eq!(sync(&own.second.machine, &own.events).await, BOTH);
    assert!(has_secret(&own.second.machine).await);
    assert!(sync(&own.second.machine, &[]).await.is_empty(), "once");

    // The process stops right after that write: the next start handles both.
    let store = Arc::new(FaultyStore::new(new().await));
    let own = own_devices(store.clone()).await;
    store.then(Then::CrashAfter, 0);
    let second = &own.second.machine;
    until_crash(
        &store,
        second.receive_sync_changes(changes(&own.events), &untrusted()),
    )
    .await;
    let second = restart(&store).await;
    assert_eq!(sync(&second, &[]).await, BOTH);
    assert!(has_secret(&second).await);
    assert!(sync(&second, &[]).await.is_empty(), "once");

    // It stops after the event was handled and saved (with its mark),
    // before it was forgotten: the next start releases it again, without
    // handling it again; nothing is lost.
    let store = Arc::new(FaultyStore::new(new().await));
    let own = own_devices(store.clone()).await;
    store.then(Then::CrashBefore, 1);
    let second = &own.second.machine;
    until_crash(
        &store,
        second.receive_sync_changes(changes(&own.events), &untrusted()),
    )
    .await;
    let second = restart(&store).await;
    assert_eq!(sync(&second, &[]).await, BOTH);
    assert!(has_secret(&second).await);
    assert!(sync(&second, &[]).await.is_empty(), "then forgotten");

    // It stops before the write that accepts the session lands: nothing of
    // it was stored; the sync comes again (the client did not advance its
    // token), and both are handled.
    let store = Arc::new(FaultyStore::new(new().await));
    let own = own_devices(store.clone()).await;
    store.then(Then::CrashBefore, 0);
    let second = &own.second.machine;
    until_crash(
        &store,
        second.receive_sync_changes(changes(&own.events), &untrusted()),
    )
    .await;
    let second = restart(&store).await;
    assert_eq!(sync(&second, &own.events).await, BOTH);
    assert!(has_secret(&second).await);
}

#[async_test]
async fn test_an_event_and_a_secret_in_first_messages_survive_every_crash_and_writer() {
    Box::pin(carried(async || MemoryStore::new())).await;
}

#[async_test]
async fn test_an_event_and_a_secret_in_first_messages_survive_every_crash_and_writer_on_sqlite()
 {
    let dirs: std::sync::Mutex<Vec<tempfile::TempDir>> = Default::default();
    let new = async || {
        let (dir, store) = sqlite().await;
        dirs.lock().unwrap().push(dir);
        store
    };
    Box::pin(carried(new)).await;
}

/// How many events the stored account keeps.
async fn kept<S: CryptoStore>(store: &S) -> usize
where
    S::Error: std::fmt::Debug,
{
    stored(store).await.pickle().hybrid_kept.pending.len()
}

#[async_test]
async fn test_a_kept_message_is_released_once_by_a_process_while_its_forget_is_refused() {
    let store = Arc::new(FaultyStore::new(MemoryStore::new()));
    let own = own_devices(store.clone()).await;
    let second = &own.second.machine;
    // Every forget refused: each released once, and every sync succeeds
    // (the next one tries the forget again).
    store.refuse_forgets(usize::MAX);
    assert_eq!(sync(second, &own.events).await, BOTH);
    assert_eq!(kept(&*store).await, 1, "the event's content");
    for _ in 0..3 {
        assert!(sync(second, &[]).await.is_empty());
    }
    assert!(has_secret(second).await);
    // Once a forget lands, the store keeps nothing.
    store.refuse_forgets(0);
    assert!(sync(second, &[]).await.is_empty());
    assert_eq!(kept(&*store).await, 0);
}

#[async_test]
async fn test_a_kept_message_handled_before_a_crash_is_released_again_but_not_handled_again() {
    let store = Arc::new(FaultyStore::new(MemoryStore::new()));
    let (alice, bob) = pair(store.clone(), (false, false), 0).await;
    let request = json!({
        "from_device": alice.ids.1,
        "methods": ["m.sas.v1"],
        "transaction_id": "the-flow",
        "timestamp": MilliSecondsSinceUnixEpoch::now(),
    });
    let request = send(&alice, &bob, "m.key.verification.request", request).await;
    // It stops after the content was handled and saved with its mark,
    // before it was forgotten.
    store.then(Then::CrashBefore, 1);
    let sync_changes = changes(std::slice::from_ref(&request));
    until_crash(
        &store,
        bob.machine.receive_sync_changes(sync_changes, &untrusted()),
    )
    .await;
    let requests = bob.machine.get_verification_requests(alice.ids.0);
    assert_eq!(requests.len(), 1, "handled");
    // The next start releases it to the application again, without the
    // verification machine seeing it again; then it is forgotten.
    let bob = open(bob_ids(), store.clone()).await;
    assert_eq!(sync(&bob, &[]).await, ["m.key.verification.request"]);
    assert!(bob.get_verification_requests(alice.ids.0).is_empty());
    assert!(sync(&bob, &[]).await.is_empty());
    assert_eq!(kept(&*store).await, 0);
}

#[async_test]
async fn test_a_kept_message_whose_save_always_fails_is_given_up_and_the_syncs_go_on() {
    let store = Arc::new(FaultyStore::new(MemoryStore::new()));
    let (alice, bob) = pair(store.clone(), (false, false), 0).await;
    let carol = Dev::new(carol_ids()).await;
    introduce(&carol, &bob).await;
    claim(&carol, &bob, (false, false), 1).await;
    store
        .poison
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let first = send(&alice, &bob, "org.example.first", json!({})).await;
    // Kept; its handling's save fails at that sync's end and the next one's
    // start, which goes on; at the third failure it is given up.
    assert!(sync(&bob.machine, &[first]).await.is_empty());
    let key = share(&carol, &bob).await;
    assert_eq!(sync(&bob.machine, &[key]).await, ["utd", "m.room_key"]);
    assert!(sync(&bob.machine, &[]).await.is_empty());
    assert_eq!(kept(&*store).await, 0);
    assert_eq!(sessions(&*store, &alice).await, 1, "its session stays");
}

#[async_test]
async fn test_a_first_message_past_the_kept_bound_is_not_accepted_until_the_next_sync() {
    let store = Arc::new(MemoryStore::new());
    let bob = Dev::on(bob_ids(), store.clone()).await;
    let senders = [
        Dev::new(alice_ids()).await,
        Dev::new(carol_ids()).await,
        Dev::new(dave_ids()).await,
    ];
    let mut events = vec![];
    // Each kept as its event (ciphertext in base64) and its plaintext:
    // about 0.7 of the bound, so the second takes the kept events past it.
    let pad = "x".repeat(hybrid_olm_glue::responder::KEPT_MAX.1 * 3 / 10);
    for (n, x) in senders.iter().enumerate() {
        introduce(x, &bob).await;
        claim(x, &bob, (false, false), n).await;
        let content = json!({ "pad": pad });
        events.push(send(x, &bob, "org.example.big", content).await);
    }
    let big = "org.example.big";
    assert_eq!(sync(&bob.machine, &events).await, [big, big]);
    // The third was held, nothing of it spent; accepted by the next sync.
    assert_eq!(sessions(&*store, &senders[2]).await, 0);
    assert_eq!(sync(&bob.machine, &[]).await, [big]);
    assert_eq!(sessions(&*store, &senders[2]).await, 1);
    assert_eq!(kept(&*store).await, 0);
}

#[async_test]
async fn test_a_senders_events_come_out_in_the_order_they_arrived() {
    let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
    let plain = |from: &UserId, n: u8| json!({ "sender": from, "type": "org.example.plain", "content": { "n": n } });
    let carol = carol_ids().0;
    let mut sent = vec![];
    for name in ["a", "b", "c"] {
        sent.push(send(&alice, &bob, &format!("org.example.{name}"), json!({})).await);
    }
    let [a, b, c] = <[Value; 3]>::try_from(sent).unwrap();
    let arrived = [
        plain(carol, 0),
        a,
        plain(carol, 1),
        b,
        plain(alice.ids.0, 2),
        c,
        plain(carol, 3),
    ];
    let (out, _) = bob
        .machine
        .receive_sync_changes(changes(&arrived), &untrusted())
        .await
        .unwrap();
    let name = |e: &ProcessedToDeviceEvent| match e {
        ProcessedToDeviceEvent::PlainText(raw) => {
            let n: Value = raw.get_field("content").unwrap().unwrap();
            format!("plain{}", n["n"])
        }
        other => kinds(std::slice::from_ref(other)).remove(0),
    };
    // Alice's after her first message, which waited for the write: in the
    // order they arrived among hers; Carol's, unaffected, in theirs.
    assert_eq!(
        out.iter().map(name).collect::<Vec<_>>(),
        [
            "plain0",
            "org.example.a",
            "plain1",
            "plain3",
            "org.example.b",
            "plain2",
            "org.example.c"
        ]
    );
}

// ---- the hold of section 9.1 ------------------------------------------------------

/// The keys queries `machine` would send for `user`, answered with no device
/// of theirs.
async fn queries_for(machine: &OlmMachine, user: &UserId) -> usize {
    let mut n = 0;
    for r in machine.outgoing_requests().await.unwrap() {
        let AnyOutgoingRequest::KeysQuery(q) = r.request() else {
            continue;
        };
        if q.device_keys.contains_key(user) {
            n += 1;
            let none = json!({ "device_keys": { user: {} } });
            let answer: get_keys::v3::Response = ruma_response_from_json(&none);
            machine
                .mark_request_as_sent(r.request_id(), &answer)
                .await
                .unwrap();
        }
    }
    n
}

#[async_test]
async fn test_a_held_first_message_asks_once_and_waits_for_its_device() {
    let bob = Dev::new(bob_ids()).await;
    let alice = Dev::new(alice_ids()).await;
    learn(&alice.machine, &bob).await;
    claim(&alice, &bob, (false, false), 0).await;
    let key = share(&alice, &bob).await;
    assert!(sync(&bob.machine, &[key.clone()]).await.is_empty());
    assert_eq!(queries_for(&bob.machine, alice.ids.0).await, 1);
    // The answer did not have the device: not processed again, and not asked
    // again, by later syncs or by the same message arriving once more.
    for events in [vec![], vec![key.clone()], vec![]] {
        assert!(sync(&bob.machine, &events).await.is_empty());
        assert_eq!(queries_for(&bob.machine, alice.ids.0).await, 0);
    }
    // Once the device is known: processed, once.
    learn(&bob.machine, &alice).await;
    assert_eq!(sync(&bob.machine, &[]).await, ["m.room_key"]);
    assert!(sync(&bob.machine, &[]).await.is_empty());
}

#[async_test]
async fn test_held_first_messages_of_one_user_ask_for_their_devices_once() {
    let bob = Dev::new(bob_ids()).await;
    let one = Dev::new(alice_ids()).await;
    let two = one.own((alice_ids().0, device_id!("ALICE2")), MemoryStore::new()).await;
    let mut keys = vec![];
    for (n, x) in [&one, &two].into_iter().enumerate() {
        learn(&x.machine, &bob).await;
        claim(x, &bob, (false, false), n).await;
        keys.push(share(x, &bob).await);
    }
    assert!(sync(&bob.machine, &keys[..1]).await.is_empty());
    assert_eq!(queries_for(&bob.machine, alice_ids().0).await, 1);
    // Another key of the same user (any key the sender names) while one of
    // theirs is held: not asked again.
    assert!(sync(&bob.machine, &keys[1..]).await.is_empty());
    assert_eq!(queries_for(&bob.machine, alice_ids().0).await, 0);
    learn_all(&bob.machine, &[&one, &two]).await;
    assert_eq!(sync(&bob.machine, &[]).await, ["m.room_key", "m.room_key"]);
}

#[async_test]
async fn test_a_held_first_message_retried_by_a_refused_write_is_retried_again() {
    let store = Arc::new(FaultyStore::new(MemoryStore::new()));
    let bob = Dev::on(bob_ids(), store.clone()).await;
    let alice = Dev::new(alice_ids()).await;
    learn(&alice.machine, &bob).await;
    claim(&alice, &bob, (false, false), 0).await;
    assert!(
        sync(&bob.machine, &[share(&alice, &bob).await])
            .await
            .is_empty()
    );
    learn(&bob.machine, &alice).await;
    // Its retry's write is refused once: the hold changes only with the
    // write that committed, so the next attempt retries it again.
    store.fail(Fault::Before, 1);
    assert_eq!(sync(&bob.machine, &[]).await, ["m.room_key"]);
    assert_eq!(sessions(&*store, &alice).await, 1);
    // Every attempt refused: the sync fails, the message is still held.
    let store = Arc::new(FaultyStore::new(MemoryStore::new()));
    let bob = Dev::on(bob_ids(), store.clone()).await;
    let alice = Dev::new(alice_ids()).await;
    learn(&alice.machine, &bob).await;
    claim(&alice, &bob, (false, false), 0).await;
    assert!(
        sync(&bob.machine, &[share(&alice, &bob).await])
            .await
            .is_empty()
    );
    learn(&bob.machine, &alice).await;
    store.fail(Fault::Before, 3);
    assert!(
        bob.machine
            .receive_sync_changes(changes(&[]), &untrusted())
            .await
            .is_err()
    );
    assert_eq!(sync(&bob.machine, &[]).await, ["m.room_key"]);
}

// ---- the session cache -------------------------------------------------------------

#[async_test]
async fn test_a_new_session_is_not_in_the_cache_before_its_write_lands() {
    let store = Arc::new(FaultyStore::new(MemoryStore::new()));
    let (alice, bob) = pair(store.clone(), (false, false), 0).await;
    let key = share(&alice, &bob).await;
    store.then(Then::CrashBefore, 0);
    let settings = untrusted();
    let sync = bob.machine.receive_sync_changes(changes(&[key]), &settings);
    let mut sync = std::pin::pin!(sync);
    tokio::select! {
        _ = &mut sync => panic!("the write was to stop before the store"),
        _ = store.crashed.notified() => {}
    }
    // The write is under way: its session is not in the cache, so nothing
    // can be sent on it yet.
    let (user, device) = alice.ids;
    let alice = bob
        .machine
        .get_device(user, device, None)
        .await
        .unwrap()
        .unwrap();
    let content = json!({});
    let reply = alice.encrypt_event_raw("org.example", &content, CollectStrategy::AllDevices);
    assert!(reply.await.is_err(), "no session to send on");
}

// ---- two processes of one device racing on SQLite ----------------------------------

/// What a sync came out as, or its error.
fn outcome<K, E: std::fmt::Display>(
    result: &Result<(Vec<ProcessedToDeviceEvent>, K), E>,
) -> Result<Vec<String>, String> {
    result
        .as_ref()
        .map(|(e, _)| kinds(e))
        .map_err(|e| e.to_string())
}

/// Two `SqliteCryptoStore` instances on one file (two processes of one
/// device), their machines syncing at once on a multi-thread runtime: two
/// different first messages, then one to both. A sync that fails is
/// delivered again (the client keeps its token). Each first message is
/// accepted exactly once; how many syncs failed is printed (README item 32).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_two_sqlite_instances_racing_accept_each_first_message_once() {
    let mut failed = 0;
    let rounds = 20;
    for _ in 0..rounds {
        let dir = tempfile::tempdir().unwrap();
        let one = Arc::new(SqliteCryptoStore::open(dir.path(), None).await.unwrap());
        let two = SqliteCryptoStore::open(dir.path(), None).await.unwrap();
        let bob = Dev::on(bob_ids(), one.clone()).await;
        let other = open(bob_ids(), two).await;
        let (alice, carol, dave) = (
            Dev::new(alice_ids()).await,
            Dev::new(carol_ids()).await,
            Dev::new(dave_ids()).await,
        );
        for (n, x) in [&alice, &carol, &dave].into_iter().enumerate() {
            introduce(x, &bob).await;
            claim(x, &bob, (false, false), n).await;
        }
        assert!(sync(&bob.machine, &[]).await.is_empty());
        assert!(sync(&other, &[]).await.is_empty());
        let mut race =
            async |a: Value, b: Value| {
                let (m1, m2) = (bob.machine.clone(), other.clone());
                let (e1, e2) = (a.clone(), b.clone());
                let s = untrusted();
                let t1 = tokio::spawn(async move {
                    outcome(&m1.receive_sync_changes(changes(&[e1]), &s).await)
                });
                let s = untrusted();
                let t2 = tokio::spawn(async move {
                    outcome(&m2.receive_sync_changes(changes(&[e2]), &s).await)
                });
                let mut out = vec![];
                for (t, machine, e) in [(t1, &bob.machine, a), (t2, &other, b)] {
                    match t.await.unwrap() {
                        Ok(kinds) => out.extend(kinds),
                        Err(_) => {
                            failed += 1;
                            out.extend(sync(machine, &[e]).await);
                        }
                    }
                }
                out.sort();
                out
            };
        let (a, c) = (share(&alice, &bob).await, share(&carol, &bob).await);
        assert_eq!(race(a, c).await, ["m.room_key", "m.room_key"]);
        let d = share(&dave, &bob).await;
        assert_eq!(race(d.clone(), d).await, ["m.room_key", "utd"]);
        for x in [&alice, &carol, &dave] {
            assert_eq!(sessions(&*one, x).await, 1);
        }
    }
    println!("syncs that failed: {failed} of {} racing", rounds * 4);
}

// ---- a build without the feature in between ----------------------------------------

/// Writes the stored account as a build without the feature would: the same
/// pickle without the prekeys (the SQLite store's own row, unencrypted).
async fn written_without_the_feature(dir: &std::path::Path) {
    let store = SqliteCryptoStore::open(dir, None).await.unwrap();
    let mut pickle = stored(&store).await.pickle();
    (pickle.hybrid_prekeys, pickle.hybrid_kept) = (None, Default::default());
    let value = rmp_serde::to_vec_named(&pickle).unwrap();
    let db = rusqlite::Connection::open(dir.join("matrix-sdk-crypto.sqlite3")).unwrap();
    let n = db
        .execute("UPDATE kv SET value = ?1 WHERE key = 'account'", [value])
        .unwrap();
    assert_eq!(n, 1);
}

/// The one-time and reusable KEM keys of an upload.
fn kem_keys(upload: &Value) -> (Vec<String>, Vec<String>) {
    let ids = |section: &str| {
        let keys = upload[section].as_object().into_iter().flatten();
        let kem = keys.filter(|(id, _)| id.starts_with(&format!("{KEM}:")));
        kem.map(|(_, key)| key["key"].as_str().unwrap().to_owned())
            .collect()
    };
    (ids("one_time_keys"), ids("fallback_keys"))
}

#[async_test]
async fn test_prekeys_dropped_by_a_build_without_the_feature_are_replaced_at_once() {
    let (dir, store) = sqlite().await;
    let bob = Dev::on(bob_ids(), store).await;
    let (old_one_time, old_reusable) = kem_keys(&bob.upload);
    assert_eq!((old_one_time.len(), old_reusable.len()), (50, 1));
    drop(bob);
    written_without_the_feature(dir.path()).await;

    // Started with the feature again: the loss is certain (the store's mark
    // is set and the account has no prekeys), so new one-time prekeys and a
    // new reusable one are made at the load, and uploaded first.
    let machine = open(
        bob_ids(),
        SqliteCryptoStore::open(dir.path(), None).await.unwrap(),
    )
    .await;
    let health = machine.hybrid_prekey_health().await.unwrap();
    assert!(!health.needs_retirement && health.last_error.is_none());
    let (one_time, reusable) = kem_keys(&first_upload(&machine).await);
    assert_eq!((one_time.len(), reusable.len()), (50, 1));
    assert!(
        one_time
            .iter()
            .chain(&reusable)
            .all(|k| !old_one_time.contains(k))
    );
    assert_ne!(reusable, old_reusable);
    drop(machine);
    // Kept across a restart: nothing more is made.
    let machine = open(
        bob_ids(),
        SqliteCryptoStore::open(dir.path(), None).await.unwrap(),
    )
    .await;
    let upload = machine.outgoing_requests().await.unwrap();
    assert!(
        !upload
            .iter()
            .any(|r| matches!(r.request(), AnyOutgoingRequest::KeysUpload(_)))
    );

    // A store that never held prekeys (an upstream build's, before the
    // switch) gets them the same way, only not reported as a loss.
    let (dir, store) = sqlite().await;
    drop(open(bob_ids(), store).await);
    written_without_the_feature(dir.path()).await;
    let db = rusqlite::Connection::open(dir.path().join("matrix-sdk-crypto.sqlite3")).unwrap();
    db.execute("DELETE FROM kv WHERE key LIKE '%x-hybrid-olm%'", ())
        .unwrap();
    let machine = open(
        bob_ids(),
        SqliteCryptoStore::open(dir.path(), None).await.unwrap(),
    )
    .await;
    assert!(
        !machine
            .hybrid_prekey_health()
            .await
            .unwrap()
            .needs_retirement
    );
}
