//! The account write on IndexedDB, in a real browser: two store instances
//! on one database (two tabs of one device, with no lock between them), the
//! compare-and-swap of a write prepared from a replaced state, the single
//! transaction that stores all of a sync's write or none of it, and two
//! machines accepting first messages at once. With and without the store
//! cipher.
#![cfg(target_arch = "wasm32")]

use std::{collections::BTreeMap, iter, sync::Arc};

use futures_util::future::join;
use matrix_sdk_common::deserialized_responses::ProcessedToDeviceEvent;
use matrix_sdk_crypto::{
    Account, DecryptionSettings, DeviceData, EncryptionSettings, EncryptionSyncChanges,
    GossipRequest, OlmMachine, OlmMachineBuilder, SecretInfo, TrustRequirement,
    store::{
        CryptoStore, IntoCryptoStore, MemoryStore,
        types::{Changes, DeviceChanges, PendingChanges},
    },
    types::requests::{AnyOutgoingRequest, ToDeviceRequest},
};
use matrix_sdk_indexeddb::IndexeddbCryptoStore;
use matrix_sdk_test::ruma_response_from_json;
use ruma::{
    DeviceId, OneTimeKeyAlgorithm, OwnedOneTimeKeyId, RoomId, TransactionId, UInt, UserId,
    api::client::{
        keys::{claim_keys::v3::Response as ClaimResponse, get_keys, upload_keys},
        to_device::send_event_to_device::v3::Response as ToDeviceResponse,
    },
    device_id,
    events::secret::request::SecretName,
    room_id,
    serde::Raw,
    user_id,
};
use serde_json::{Value, json};
use wasm_bindgen_test::wasm_bindgen_test;

wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const KEM: &str = pqolm::KEM_KEY_ALGORITHM;
const CURVE: &str = pqolm::SIGNED_CURVE25519;

type Ids = (&'static UserId, &'static DeviceId);

fn alice_ids() -> Ids {
    (user_id!("@alice:localhost"), device_id!("ALICE"))
}

fn bob_ids() -> Ids {
    (user_id!("@bob:example.org"), device_id!("BOB"))
}

fn carol_ids() -> Ids {
    (user_id!("@carol:localhost"), device_id!("CAROL"))
}

fn room() -> &'static RoomId {
    room_id!("!room:localhost")
}

fn untrusted() -> DecryptionSettings {
    DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    }
}

/// A database name no earlier run used.
fn fresh(name: &str) -> String {
    format!("{name}-{}", js_sys::Date::now())
}

/// An instance of the store on database `name`, with the store cipher if
/// `passphrase` (as a real client opens it).
async fn idb(name: &str, passphrase: Option<&str>) -> IndexeddbCryptoStore {
    match passphrase {
        Some(p) => IndexeddbCryptoStore::open_with_passphrase(name, p)
            .await
            .unwrap(),
        None => IndexeddbCryptoStore::open_with_name(name).await.unwrap(),
    }
}

async fn open(ids: Ids, store: impl IntoCryptoStore) -> OlmMachine {
    OlmMachineBuilder::new(ids.0, ids.1)
        .with_crypto_store(store)
        .build()
        .await
        .unwrap()
}

/// A device after its first key upload: its machine and what it uploaded.
struct Dev {
    ids: Ids,
    machine: OlmMachine,
    upload: Value,
    /// The `/keys/query` answer for its user's cross-signing identity and
    /// this device, signed by it.
    answer: Value,
}

impl Dev {
    async fn new(ids: Ids) -> Dev {
        Self::on(ids, MemoryStore::new()).await
    }

    async fn on(ids: Ids, store: impl IntoCryptoStore) -> Dev {
        let machine = open(ids, store).await;
        let upload = first_upload(&machine).await;
        let answer = cross_sign(&machine).await;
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

    fn curve25519(&self) -> String {
        self.machine.identity_keys().curve25519.to_base64()
    }
}

async fn first_upload(machine: &OlmMachine) -> Value {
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

/// `machine` learns `answer` as the answer to a `/keys/query` of its own.
async fn learn_answer(machine: &OlmMachine, answer: &Value) {
    let response: get_keys::v3::Response = ruma_response_from_json(answer);
    machine
        .mark_request_as_sent(&TransactionId::new(), &response)
        .await
        .unwrap();
}

/// `machine` learns `other`'s device and its owner's identity, which signs
/// it: with the feature on, nothing is sent to or taken from a device its
/// owner's identity does not sign (`packages/pqolm/SPEC.md`, section 1).
async fn learn(machine: &OlmMachine, other: &Dev) {
    learn_answer(machine, &other.answer).await;
}

/// Makes a cross-signing identity for `machine`'s user, shows it to the
/// machine (its own identity is then verified), and returns the
/// `/keys/query` answer showing it and the machine's device, signed by it.
async fn cross_sign(machine: &OlmMachine) -> Value {
    let requests = machine.bootstrap_cross_signing(true).await.unwrap();
    let keys = requests.upload_signing_keys_req;
    let (user, device) = (machine.user_id(), machine.device_id());
    let upload = serde_json::to_value(&requests.upload_signatures_req.signed_keys).unwrap();
    let own = machine.get_device(user, device, None).await.unwrap().unwrap();
    let mut signed = serde_json::to_value(own.as_device_keys()).unwrap();
    let added = upload[user.as_str()][device.as_str()]["signatures"][user.as_str()].clone();
    let signatures = signed["signatures"][user.as_str()].as_object_mut().unwrap();
    signatures.extend(added.as_object().unwrap().clone());
    let answer = json!({
        "device_keys": { user: { device: signed } },
        "master_keys": { user: keys.master_key },
        "self_signing_keys": { user: keys.self_signing_key },
        "user_signing_keys": { user: keys.user_signing_key },
    });
    learn_answer(machine, &answer).await;
    answer
}

async fn introduce(a: &Dev, b: &Dev) {
    learn(&a.machine, b).await;
    learn(&b.machine, a).await;
}

/// `alice`'s session with `bob` from `bob`'s `n`th one-time keys, claimed by
/// calling `get_missing_sessions` until it returns nothing.
async fn claim(alice: &Dev, bob: &Dev, n: usize) {
    let (user, device) = bob.ids;
    while let Some((id, request)) = alice
        .machine
        .get_missing_sessions(iter::once(user))
        .await
        .unwrap()
    {
        let (key_id, key) = match request.one_time_keys[user][device].as_str() {
            KEM => bob.key(KEM, false, n),
            _ => bob.key(CURVE, false, n),
        };
        let key_id = OwnedOneTimeKeyId::try_from(key_id.as_str()).unwrap();
        let key = Raw::from_json(serde_json::value::to_raw_value(&key).unwrap());
        let answer = ClaimResponse::new(BTreeMap::from([(
            user.to_owned(),
            BTreeMap::from([(device.to_owned(), BTreeMap::from([(key_id, key)]))]),
        )]));
        alice
            .machine
            .mark_request_as_sent(&id, &answer)
            .await
            .unwrap();
    }
}

fn event(from: &Dev, content: &str) -> Value {
    let content: Value = serde_json::from_str(content).unwrap();
    json!({ "sender": from.ids.0, "type": "m.room.encrypted", "content": content })
}

/// `from` shares its room key with `to`: a first message, the one event.
async fn share(from: &Dev, to: &Dev) -> Value {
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
    assert_eq!(events.len(), 1);
    events.pop().unwrap()
}

fn changes(events: &[Value]) -> EncryptionSyncChanges<'static> {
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

fn kinds(events: &[ProcessedToDeviceEvent]) -> Vec<String> {
    let kind = |e: &ProcessedToDeviceEvent| match e {
        ProcessedToDeviceEvent::Decrypted { raw, .. } => raw.get_field("type").unwrap().unwrap(),
        ProcessedToDeviceEvent::UnableToDecrypt { .. } => "utd".to_owned(),
        ProcessedToDeviceEvent::PlainText(_) => "plain".to_owned(),
        ProcessedToDeviceEvent::Invalid(_) => "invalid".to_owned(),
    };
    events.iter().map(kind).collect()
}

/// One sync: what each event came out as. A sync that fails is delivered
/// again (the client keeps its token).
async fn sync(machine: &OlmMachine, events: &[Value]) -> Vec<String> {
    match machine
        .receive_sync_changes(changes(events), &untrusted())
        .await
    {
        Ok((events, _)) => kinds(&events),
        Err(_) => {
            let again = machine
                .receive_sync_changes(changes(events), &untrusted())
                .await;
            kinds(&again.unwrap().0)
        }
    }
}

async fn generation(store: &IndexeddbCryptoStore) -> u64 {
    store
        .load_account()
        .await
        .unwrap()
        .unwrap()
        .hybrid_prekeys()
        .generation()
}

async fn sessions(store: &IndexeddbCryptoStore, with: &str) -> usize {
    store
        .get_sessions(with)
        .await
        .unwrap()
        .map_or(0, |s| s.len())
}

/// Whether the stored prekeys still hold the one-time prekey `id`.
async fn holds_one_time_prekey(store: &IndexeddbCryptoStore, id: &str) -> bool {
    let pickle = store.load_account().await.unwrap().unwrap().pickle();
    let account = matrix_sdk_crypto::vodozemac::olm::Account::from_pickle(pickle.pickle);
    let mut prekeys: pqolm::PrekeyStore =
        pqolm::PrekeyStore::from_pickle(pickle.hybrid_prekeys.unwrap(), &account).unwrap();
    prekeys
        .remove_one_time_prekey(id.split_once(':').map_or(id, |(_, id)| id))
        .unwrap()
}

/// A new account for Bob, stored with his own device.
async fn seed(store: &IndexeddbCryptoStore) {
    let (user, device) = bob_ids();
    let account = Account::with_device_id(user, device);
    let own = DeviceData::from_account(&account);
    let devices = DeviceChanges {
        new: vec![own],
        ..Default::default()
    };
    store
        .save_changes(Changes {
            devices,
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .save_pending_changes(PendingChanges {
            account: Some(account),
        })
        .await
        .unwrap();
}

/// A full change set written with `account`: a new session, a room key, a
/// secret request and the sync token; and how to look each up.
async fn change_set(mut account: Account, token: &str) -> (Changes, String, String, GossipRequest) {
    let mut other = Account::with_device_id(user_id!("@x:localhost"), device_id!("X"));
    let (_, session) = other.create_session_for_test_helper(&mut account).await;
    let (_, room_key) = account
        .create_group_session_pair_with_defaults(room())
        .await;
    let room_key_id = room_key.session_id().to_owned();
    let request = GossipRequest {
        request_recipient: bob_ids().0.to_owned(),
        request_id: TransactionId::new(),
        info: SecretInfo::SecretRequest(SecretName::RecoveryKey),
        sent_out: false,
    };
    let changes = Changes {
        account: Some(account),
        sessions: vec![session],
        inbound_group_sessions: vec![room_key],
        key_requests: vec![request.clone()],
        next_batch_token: Some(token.to_owned()),
        ..Default::default()
    };
    (
        changes,
        other.identity_keys().curve25519.to_base64(),
        room_key_id,
        request,
    )
}

/// Nothing of a change set from [`change_set`] is in `store`.
async fn none_of(
    store: &IndexeddbCryptoStore,
    (session_key, room_key_id, request): (&str, &str, &GossipRequest),
) {
    assert_eq!(sessions(store, session_key).await, 0, "no session");
    let room_key = store
        .get_inbound_group_session(room(), room_key_id)
        .await
        .unwrap();
    assert!(room_key.is_none(), "no room key");
    let request = store
        .get_outgoing_secret_requests(&request.request_id)
        .await
        .unwrap();
    assert!(request.is_none(), "no secret request");
}

// ---- a write prepared from a replaced state ------------------------------------------

async fn stale_write(name: &str, passphrase: Option<&str>) {
    let name = &fresh(name);
    let one = idb(name, passphrase).await;
    let two = idb(name, passphrase).await;
    seed(&one).await;
    let (first, second) = (
        one.load_account().await.unwrap().unwrap(),
        two.load_account().await.unwrap().unwrap(),
    );
    let before = generation(&one).await;
    let changes = Changes {
        account: Some(first),
        next_batch_token: Some("first".into()),
        ..Default::default()
    };
    one.save_changes(changes).await.unwrap();
    assert_eq!(
        generation(&two).await,
        before + 1,
        "the second instance reads it"
    );

    // The second instance writes a full change set with the account it
    // loaded before: refused, and none of it is stored.
    let (stale, key, room_key, request) = change_set(second, "second").await;
    assert!(two.save_changes(stale).await.is_err(), "refused");
    let three = idb(name, passphrase).await;
    for store in [&one, &two, &three] {
        assert_eq!(generation(store).await, before + 1);
        assert_eq!(
            store.next_batch_token().await.unwrap().as_deref(),
            Some("first")
        );
        none_of(store, (&key, &room_key, &request)).await;
    }
}

#[wasm_bindgen_test]
async fn a_write_from_a_second_instance_holding_a_replaced_state_stores_nothing() {
    stale_write("hybrid_stale_write", None).await;
}

#[wasm_bindgen_test]
async fn a_write_from_a_second_instance_holding_a_replaced_state_stores_nothing_with_the_cipher() {
    stale_write("hybrid_stale_write_cipher", Some("passphrase")).await;
}

// ---- a failure after the check ---------------------------------------------------------

/// Makes a later `put` of this page's IndexedDB fail, once: `sync` throws
/// when the request into object store `store` is made; `async` turns the put
/// of the account after the next `skip` into an `add`, which fails when the
/// request runs (the key exists), after the check.
fn fail_next_put(mode: &str, store: &str, skip: usize) {
    let js = format!(
        r#"(function() {{
  const P = IDBObjectStore.prototype;
  if (!P.__put) P.__put = P.put;
  globalThis.__failMode = "{mode}";
  globalThis.__failStore = "{store}";
  globalThis.__failSkip = {skip};
  P.put = function(value, key) {{
    if (globalThis.__failMode === "sync" && this.name === globalThis.__failStore) {{
      globalThis.__failMode = null;
      throw new DOMException("injected", "DataError");
    }}
    if (globalThis.__failMode === "async" && key === "account" && globalThis.__failSkip-- === 0) {{
      globalThis.__failMode = null;
      return this.add(value, key);
    }}
    return P.__put.call(this, value, key);
  }};
}})()"#
    );
    js_sys::eval(&js).unwrap();
}

async fn failing_write(name: &str, mode: &str, store_name: &str) {
    let name = &fresh(name);
    let store = idb(name, Some("passphrase")).await;
    seed(&store).await;
    let account = store.load_account().await.unwrap().unwrap();
    let before = generation(&store).await;
    let (changes, key, room_key, request) = change_set(account, "failed").await;
    fail_next_put(mode, store_name, 0);
    assert!(
        store.save_changes(changes).await.is_err(),
        "the write failed"
    );
    let again = idb(name, Some("passphrase")).await;
    for store in [&store, &again] {
        assert_eq!(generation(store).await, before);
        assert_eq!(store.next_batch_token().await.unwrap(), None);
        none_of(store, (&key, &room_key, &request)).await;
    }
}

#[wasm_bindgen_test]
async fn a_put_that_fails_after_the_check_stores_nothing_of_the_write() {
    failing_write("hybrid_fail_sync", "sync", "session").await;
}

#[wasm_bindgen_test]
async fn a_request_that_fails_after_the_check_stores_nothing_of_the_write() {
    failing_write("hybrid_fail_async", "async", "").await;
}

// ---- two machines on two instances at once --------------------------------------------

/// Bob's device in two tabs (two instances of one database, each with a
/// machine), and Alice and Carol, each holding a session with it.
async fn two_tabs(name: &str) -> (Arc<IndexeddbCryptoStore>, Dev, OlmMachine, Dev, Dev) {
    let name = &fresh(name);
    let one = Arc::new(idb(name, Some("passphrase")).await);
    let two = idb(name, Some("passphrase")).await;
    let bob = Dev::on(bob_ids(), one.clone()).await;
    let other = open(bob_ids(), two).await;
    let (alice, carol) = (Dev::new(alice_ids()).await, Dev::new(carol_ids()).await);
    for (n, x) in [&alice, &carol].into_iter().enumerate() {
        introduce(x, &bob).await;
        claim(x, &bob, n).await;
    }
    assert!(sync(&bob.machine, &[]).await.is_empty());
    assert!(sync(&other, &[]).await.is_empty());
    (one, bob, other, alice, carol)
}

#[wasm_bindgen_test]
async fn two_tabs_accept_two_first_messages_at_once() {
    let (store, bob, other, alice, carol) = two_tabs("hybrid_two_tabs").await;
    let (from_alice, from_carol) = (share(&alice, &bob).await, share(&carol, &bob).await);
    let prekey = |e: &Value| e["content"]["x.kem"]["key_id"].as_str().unwrap().to_owned();
    let (for_alice, for_carol) = (prekey(&from_alice), prekey(&from_carol));
    let (a, c) = join(
        sync(&bob.machine, &[from_alice.clone()]),
        sync(&other, &[from_carol.clone()]),
    )
    .await;
    assert_eq!(
        (a, c),
        (vec!["m.room_key".to_owned()], vec!["m.room_key".to_owned()])
    );
    assert_eq!(sessions(&store, &alice.curve25519()).await, 1);
    assert_eq!(sessions(&store, &carol.curve25519()).await, 1);
    assert!(!holds_one_time_prekey(&store, &for_alice).await, "spent");
    assert!(!holds_one_time_prekey(&store, &for_carol).await, "spent");
    // Each again, to the other tab: refused.
    let (a, c) = join(
        sync(&other, &[from_alice]),
        sync(&bob.machine, &[from_carol]),
    )
    .await;
    assert_eq!((a, c), (vec!["utd".to_owned()], vec!["utd".to_owned()]));
}

#[wasm_bindgen_test]
async fn two_tabs_given_the_same_first_message_at_once_accept_it_once() {
    let (store, bob, other, alice, _) = two_tabs("hybrid_same_message").await;
    let from_alice = share(&alice, &bob).await;
    let (one, two) = join(
        sync(&bob.machine, &[from_alice.clone()]),
        sync(&other, &[from_alice]),
    )
    .await;
    let mut all: Vec<String> = one.into_iter().chain(two).collect();
    all.sort();
    assert_eq!(all, ["m.room_key", "utd"], "accepted exactly once");
    assert_eq!(sessions(&store, &alice.curve25519()).await, 1);
}

// ---- a first message's content kept until its write committed -------------------------

/// How many events the stored account keeps.
async fn kept(store: &IndexeddbCryptoStore) -> usize {
    let account = store.load_account().await.unwrap().unwrap();
    account.pickle().hybrid_kept.pending.len()
}

/// Alice's first message to Bob of a type a sync keeps until its write
/// committed (anything but a room key).
async fn kept_first_message(alice: &Dev, bob: &Dev) -> Value {
    let (user, device) = bob.ids;
    let device = alice.machine.get_device(user, device, None);
    let device = device.await.unwrap().unwrap();
    let content = json!({ "n": 1 });
    let strategy = matrix_sdk_crypto::CollectStrategy::AllDevices;
    let raw = device.encrypt_event_raw("org.example.first", &content, strategy);
    event(alice, raw.await.unwrap().json().get())
}

#[wasm_bindgen_test]
async fn a_kept_content_whose_forget_is_refused_is_released_once_and_forgotten_later() {
    let (store, bob, _, alice, _) = two_tabs("hybrid_refused_forget").await;
    let first = kept_first_message(&alice, &bob).await;
    // The sync's write lands; the forget after the release is refused.
    fail_next_put("async", "", 1);
    assert_eq!(sync(&bob.machine, &[first]).await, ["org.example.first"]);
    assert_eq!(kept(&store).await, 1);
    // The next sync forgets it, and does not release it again.
    assert!(sync(&bob.machine, &[]).await.is_empty());
    assert_eq!(kept(&store).await, 0);
    assert_eq!(sessions(&store, &alice.curve25519()).await, 1);
}

#[wasm_bindgen_test]
async fn a_kept_content_survives_a_second_tab_writing_between_the_write_and_the_forget() {
    let (store, bob, other, alice, _) = two_tabs("hybrid_kept_second_tab").await;
    let first = kept_first_message(&alice, &bob).await;
    // The first tab's forget is refused; the other tab writes the account
    // before the first tab tries again.
    fail_next_put("async", "", 1);
    assert_eq!(sync(&bob.machine, &[first]).await, ["org.example.first"]);
    assert_eq!(kept(&store).await, 1);
    // The other tab, another process, releases it too (README), and
    // forgets it; the first tab neither releases it again nor fails.
    assert_eq!(sync(&other, &[]).await, ["org.example.first"]);
    assert_eq!(kept(&store).await, 0);
    let settings = untrusted();
    let again = bob.machine.receive_sync_changes(changes(&[]), &settings);
    assert!(kinds(&again.await.unwrap().0).is_empty());
    assert!(sync(&other, &[]).await.is_empty());
    assert_eq!(kept(&store).await, 0);
    assert_eq!(sessions(&store, &alice.curve25519()).await, 1);
}
