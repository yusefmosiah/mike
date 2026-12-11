//! The initiator: the two key claims for a device that lists the hybrid
//! session algorithm and how their answers pair, the session made from the
//! claimed objects through the session set-up crate, sending on it (`x.kem`
//! with every pre-key message until a reply), and which session a device is
//! sent to on. The responder is the session set-up crate itself
//! (`pqolm::create_inbound`, then `prepare` and `commit`), on the state a
//! second machine stored after its real first key upload. Feature on only.

use std::{collections::BTreeMap, iter, sync::Arc};

use matrix_sdk_crypto::{
    CollectStrategy, DeviceData, OlmError, OlmMachine, OlmMachineBuilder,
    olm::Session,
    store::{
        CryptoStore, MemoryStore,
        types::{Changes, DeviceChanges},
    },
    types::{DeviceKeys, requests::AnyOutgoingRequest},
};
use matrix_sdk_test::{async_test, ruma_response_from_json};
use ruma::{
    DeviceId, OneTimeKeyAlgorithm, OwnedOneTimeKeyId, OwnedTransactionId, UInt, UserId,
    api::client::keys::{
        claim_keys::v3::{Request as ClaimRequest, Response as ClaimResponse},
        upload_keys,
    },
    device_id,
    serde::Raw,
    user_id,
};
use serde_json::{Map, Value, json};
use crate::trust;
use vodozemac::{
    Curve25519PublicKey,
    olm::{OlmMessage, SessionConfig},
};

const KEM: &str = pqolm::KEM_KEY_ALGORITHM;
const CURVE: &str = pqolm::SIGNED_CURVE25519;
const EVENT_TYPE: &str = "org.example.test";

fn alice() -> (&'static UserId, &'static DeviceId) {
    (user_id!("@alice:localhost"), device_id!("ALICEDEVICE"))
}

fn bob() -> (&'static UserId, &'static DeviceId) {
    (user_id!("@bob:example.org"), device_id!("BOBDEVICE"))
}

/// A machine's first key upload: its request id and body.
async fn upload(machine: &OlmMachine) -> (OwnedTransactionId, Value) {
    machine
        .outgoing_requests()
        .await
        .unwrap()
        .into_iter()
        .find_map(|r| match r.request() {
            AnyOutgoingRequest::KeysUpload(req) => Some((
                r.request_id().to_owned(),
                json!({
                    "device_keys": req.device_keys,
                    "one_time_keys": req.one_time_keys,
                    "fallback_keys": req.fallback_keys,
                }),
            )),
            _ => None,
        })
        .unwrap()
}

/// The responder: a feature-on machine whose first key upload the
/// homeserver accepted, and the objects of that upload as a homeserver hands
/// them out.
struct Peer {
    ids: (&'static UserId, &'static DeviceId),
    machine: OlmMachine,
    store: Arc<MemoryStore>,
    device_keys: Value,
    /// The `/keys/query` answer for its cross-signing identity and device.
    answer: Value,
    one_time: Map<String, Value>,
    fallback: Map<String, Value>,
}

impl Peer {
    async fn new() -> Peer {
        Self::of(bob()).await
    }

    /// The device `ids`, after its first key upload.
    async fn of(ids: (&'static UserId, &'static DeviceId)) -> Peer {
        let (user, device) = ids;
        let store = Arc::new(MemoryStore::new());
        let machine = OlmMachineBuilder::new(user, device)
            .with_crypto_store(store.clone())
            .build()
            .await
            .unwrap();
        let (id, body) = upload(&machine).await;
        let counts = BTreeMap::from([
            (
                OneTimeKeyAlgorithm::SignedCurve25519,
                UInt::new(50).unwrap(),
            ),
            (KEM.into(), UInt::new(50).unwrap()),
        ]);
        machine
            .mark_request_as_sent(&id, &upload_keys::v3::Response::new(counts))
            .await
            .unwrap();
        let section = |name: &str| body[name].as_object().unwrap().clone();
        let answer = trust::cross_sign(&machine).await;
        Peer {
            ids,
            machine,
            store,
            device_keys: answer["device_keys"][user.as_str()][device.as_str()].clone(),
            answer,
            one_time: section("one_time_keys"),
            fallback: section("fallback_keys"),
        }
    }

    fn data(&self) -> DeviceData {
        let keys: DeviceKeys = serde_json::from_value(self.device_keys.clone()).unwrap();
        DeviceData::try_from(&keys).unwrap()
    }

    fn curve25519(&self) -> Curve25519PublicKey {
        self.data().curve25519_key().unwrap()
    }

    /// The `n`th uploaded object of `kind` (one-time, or the reusable one),
    /// under its full key id.
    fn key(&self, kind: &str, reusable: bool, n: usize) -> (String, Value) {
        let section = if reusable {
            &self.fallback
        } else {
            &self.one_time
        };
        let (id, object) = section
            .iter()
            .filter(|(id, _)| id.split(':').next() == Some(kind))
            .nth(n)
            .unwrap();
        (id.clone(), object.clone())
    }

    /// `keys`, a device of the peer's own, signed by the peer's
    /// self-signing key.
    async fn sign_own(&self, keys: DeviceKeys) -> DeviceData {
        let (user, machine) = (self.ids.0, &self.machine);
        let data = DeviceData::try_from(&keys).unwrap();
        let id = data.device_id().to_owned();
        let changes = Changes {
            devices: DeviceChanges { new: vec![data], ..Default::default() },
            ..Default::default()
        };
        self.store.save_changes(changes).await.unwrap();
        let answer = trust::sign_own(machine, &self.answer, &id).await;
        trust::device(&answer, user.as_str(), id.as_str())
    }

    /// The responder's state as it stored it: its Olm account and prekeys.
    async fn responder(&self) -> Responder {
        let account = self.store.load_account().await.unwrap().unwrap();
        let pickle = account.pickle();
        let account = vodozemac::olm::Account::from_pickle(pickle.pickle);
        let store =
            pqolm::PrekeyStore::from_pickle(pickle.hybrid_prekeys.unwrap(), &account).unwrap();
        Responder { account, store }
    }

    /// `object` signed by this device, as if it had made it.
    async fn sign(&self, object: Value) -> Value {
        let (user, device) = self.ids;
        let r = self.responder().await;
        pqolm::sign_object(&r.account, user.as_str(), device.as_str(), object).unwrap()
    }
}

struct Responder {
    account: vodozemac::olm::Account,
    store: pqolm::PrekeyStore,
}

impl Responder {
    /// Accepts the first message of `content`, from `initiator`'s device
    /// object, as the session set-up crate's responder does.
    fn accept(
        &mut self,
        initiator: &Value,
        content: &Value,
    ) -> Result<pqolm::Inbound, pqolm::Error> {
        let ((user, device), (own_user, own_device)) = (alice(), bob());
        let incoming =
            pqolm::event::parse_content(&content.to_string(), &self.account.curve25519_key())?;
        let (message, kem) = incoming.require_kem()?;
        let initiator = pqolm::VerifiedDevice::from_signed_json(
            &initiator.to_string(),
            user.as_str(),
            device.as_str(),
        )?;
        let (account, store) = (&mut self.account, &mut self.store);
        pqolm::create_inbound(
            account,
            own_user.as_str(),
            own_device.as_str(),
            store,
            &initiator,
            message,
            &kem.key_id,
            &kem.ciphertext,
        )?
        .prepare(account, store)
        .map_err(|(e, _)| e)?
        .commit(account, store)
        .map_err(|(e, _)| e)
    }
}

/// The initiator: a feature-on machine on a store that knows the peer's
/// device, as a key query would have left it.
struct Initiator {
    machine: OlmMachine,
    store: Arc<MemoryStore>,
    device_keys: Value,
}

impl Initiator {
    async fn new(peer: &Peer) -> Initiator {
        Self::with_devices(vec![peer.data()], &peer.answer).await
    }

    /// A machine whose store holds `devices`, and the cross-signing identity
    /// of `answer` without its devices.
    async fn with_devices(devices: Vec<DeviceData>, answer: &Value) -> Initiator {
        let store = Arc::new(MemoryStore::new());
        let changes = Changes {
            devices: DeviceChanges {
                new: devices,
                ..Default::default()
            },
            ..Default::default()
        };
        store.save_changes(changes).await.unwrap();
        let machine = Self::open(&store).await;
        trust::cross_sign(&machine).await;
        trust::learn(&machine, &trust::identity_only(answer)).await;
        let (_, body) = upload(&machine).await;
        Initiator {
            machine,
            store,
            device_keys: body["device_keys"].clone(),
        }
    }

    /// A machine on the same store: what a restart loads.
    async fn open(store: &Arc<MemoryStore>) -> OlmMachine {
        let (user, device) = alice();
        OlmMachineBuilder::new(user, device)
            .with_crypto_store(store.clone())
            .build()
            .await
            .unwrap()
    }

    async fn restart(&mut self) {
        self.machine = Self::open(&self.store).await;
    }

    /// The first claim, from `get_missing_sessions`.
    async fn first_claim(&self) -> Option<(OwnedTransactionId, ClaimRequest)> {
        let (user, _) = bob();
        self.machine
            .get_missing_sessions(iter::once(user))
            .await
            .unwrap()
    }

    /// The key claims among the outgoing requests: the second claims.
    async fn second_claims(&self) -> Vec<(OwnedTransactionId, ClaimRequest)> {
        let requests = self.machine.outgoing_requests().await.unwrap();
        requests
            .into_iter()
            .filter_map(|r| match r.request() {
                AnyOutgoingRequest::KeysClaim(c) => Some((r.request_id().to_owned(), c.clone())),
                _ => None,
            })
            .collect()
    }

    /// Both claims for the peer: (first id, second id).
    async fn claims(&self) -> (OwnedTransactionId, OwnedTransactionId) {
        let (user, device) = bob();
        let (first, request) = self.first_claim().await.expect("a first claim");
        assert_eq!(
            request.one_time_keys[user][device],
            OneTimeKeyAlgorithm::SignedCurve25519
        );
        let mut seconds = self.second_claims().await;
        assert_eq!(seconds.len(), 1, "exactly one second claim");
        let (second, request) = seconds.pop().unwrap();
        assert_eq!(request.one_time_keys.len(), 1);
        assert_eq!(request.one_time_keys[user].len(), 1);
        assert_eq!(request.one_time_keys[user][device].as_str(), KEM);
        assert_ne!(first, second);
        (first, second)
    }

    async fn answer(&self, id: &OwnedTransactionId, response: &ClaimResponse) {
        self.machine
            .mark_request_as_sent(id, response)
            .await
            .unwrap();
    }

    /// The sessions stored for the peer.
    async fn sessions(&self, peer: &Peer) -> Vec<Session> {
        match self
            .store
            .get_sessions(&peer.curve25519().to_base64())
            .await
            .unwrap()
        {
            Some(sessions) => sessions,
            None => vec![],
        }
    }

    async fn send(&self, content: &Value) -> Result<Value, OlmError> {
        let (user, device) = bob();
        let device = self
            .machine
            .get_device(user, device, None)
            .await
            .unwrap()
            .unwrap();
        let raw = device
            .encrypt_event_raw(EVENT_TYPE, content, CollectStrategy::AllDevices)
            .await?;
        Ok(serde_json::from_str(raw.json().get()).unwrap())
    }
}

/// A `/keys/claim` answer holding `keys` for the peer's device.
fn answer(keys: &[(String, Value)]) -> ClaimResponse {
    answer_for(bob(), keys)
}

/// A `/keys/claim` answer holding `keys` for the device `ids`.
fn answer_for(ids: (&UserId, &DeviceId), keys: &[(String, Value)]) -> ClaimResponse {
    let (user, device) = ids;
    let keys = keys
        .iter()
        .map(|(id, object)| {
            let id = OwnedOneTimeKeyId::try_from(id.as_str()).unwrap();
            let raw = serde_json::value::to_raw_value(object).unwrap();
            (id, Raw::from_json(raw))
        })
        .collect();
    let devices = BTreeMap::from([(device.to_owned(), keys)]);
    ClaimResponse::new(BTreeMap::from([(user.to_owned(), devices)]))
}

/// A `/keys/claim` answer without the peer's device.
fn empty() -> ClaimResponse {
    ClaimResponse::new(BTreeMap::new())
}

/// The peer's first one-time key of each kind: `LR` = 0, `FB` = 0.
fn one_time(peer: &Peer) -> ((String, Value), (String, Value)) {
    (peer.key(CURVE, false, 0), peer.key(KEM, false, 0))
}

/// A session made through both answers, in order.
async fn established(peer: &Peer) -> Initiator {
    let alice = Initiator::new(peer).await;
    let (first, second) = alice.claims().await;
    let (curve, kem) = one_time(peer);
    alice.answer(&first, &answer(&[curve])).await;
    alice.answer(&second, &answer(&[kem])).await;
    assert_eq!(alice.sessions(peer).await.len(), 1);
    alice
}

/// The decrypted Olm payload's event content and type.
fn payload(plaintext: &[u8]) -> (Value, String) {
    let v: Value = serde_json::from_slice(plaintext).unwrap();
    (v["content"].clone(), v["type"].as_str().unwrap().to_owned())
}

// ---- the claims -------------------------------------------------------------------

#[async_test]
async fn test_a_hybrid_device_gets_a_claim_of_each_kind() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    assert!(peer.data().supports_olm());
    let (_, second) = alice.claims().await;
    // The second claim is handed out once, answered or not.
    assert!(alice.second_claims().await.is_empty());
    let (_, kem) = one_time(&peer);
    alice.answer(&second, &answer(&[kem])).await;
    assert!(alice.second_claims().await.is_empty());
}

/// README item 21: a caller that calls `get_missing_sessions` until it
/// returns nothing gets the second claim from the second call, and so has
/// the session before it shares a room key: the key goes to the new device
/// at once, and no `m.no_olm` notice does.
#[async_test]
async fn test_calling_get_missing_sessions_until_none_claims_both_before_a_share() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    let (user, device) = bob();
    let (curve, kem) = one_time(&peer);
    let (first, request) = alice.first_claim().await.expect("the first claim");
    assert_eq!(
        request.one_time_keys[user][device],
        OneTimeKeyAlgorithm::SignedCurve25519
    );
    alice.answer(&first, &answer(&[curve])).await;
    let (second, request) = alice.first_claim().await.expect("the second claim, next");
    assert_eq!(request.one_time_keys[user][device].as_str(), KEM);
    alice.answer(&second, &answer(&[kem])).await;
    assert!(alice.first_claim().await.is_none());
    assert!(alice.second_claims().await.is_empty(), "handed out once");
    assert_eq!(alice.sessions(&peer).await.len(), 1);

    let room = ruma::room_id!("!room:localhost");
    let settings = matrix_sdk_crypto::EncryptionSettings::default();
    let requests = alice
        .machine
        .share_room_key(room, iter::once(user), settings)
        .await
        .unwrap();
    let to_bob = |event_type: &str| {
        let sent = requests
            .iter()
            .filter(|r| r.event_type.to_string() == event_type);
        sent.filter(|r| r.messages.get(user).is_some_and(|d| !d.is_empty()))
            .count()
    };
    assert_eq!(to_bob("m.room.encrypted"), 1);
    assert_eq!(to_bob("m.room_key.withheld"), 0);
}

#[async_test]
async fn test_a_classical_only_device_gets_no_claim_of_either_kind() {
    let peer = Peer::new().await;
    // A device of the peer's that lists only the stock algorithms, signed by
    // its owner's identity: trusted, but without the hybrid algorithm.
    let account = matrix_sdk_crypto::olm::Account::with_device_id(peer.ids.0, device_id!("STOCK"));
    let mut keys = account.device_keys();
    keys.algorithms = vec![
        matrix_sdk_crypto::types::EventEncryptionAlgorithm::OlmV1Curve25519AesSha2,
        matrix_sdk_crypto::types::EventEncryptionAlgorithm::MegolmV1AesSha2,
    ];
    let stock = peer.sign_own(resign(&account, keys)).await;
    let alice = Initiator::with_devices(vec![stock.clone()], &peer.answer).await;
    let device = alice
        .machine
        .get_device(peer.ids.0, device_id!("STOCK"), None)
        .await
        .unwrap()
        .unwrap();
    assert!(device.is_cross_signed_by_owner(), "trusted: the refusal is by algorithm");
    assert!(!device.supports_olm(), "no Olm with a device that lacks the hybrid algorithm");
    assert!(alice.first_claim().await.is_none(), "no classical claim");
    assert!(alice.second_claims().await.is_empty(), "no hybrid claim");
    // Nothing is sent to it, whatever the caller asks.
    let raw = device
        .encrypt_event_raw(EVENT_TYPE, &json!({}), CollectStrategy::AllDevices)
        .await;
    assert!(matches!(raw, Err(OlmError::MissingSession)), "{raw:?}");
}

/// `keys` signed again by `account`, after a change.
fn resign(account: &matrix_sdk_crypto::olm::Account, mut keys: DeviceKeys) -> DeviceKeys {
    keys.signatures = Default::default();
    let mut v = serde_json::to_value(&keys).unwrap();
    v.as_object_mut().unwrap().remove("unsigned");
    let signed = pqolm::sign_object(
        &vodozemac::olm::Account::from_pickle(account.pickle().pickle),
        keys.user_id.as_str(),
        keys.device_id.as_str(),
        v,
    )
    .unwrap();
    serde_json::from_value(signed).unwrap()
}

#[async_test]
async fn test_both_answers_pair_in_either_order() {
    let peer = Peer::new().await;
    for curve_first in [true, false] {
        let alice = Initiator::new(&peer).await;
        let (first, second) = alice.claims().await;
        let (curve, kem) = one_time(&peer);
        let answers = [(&first, answer(&[curve])), (&second, answer(&[kem]))];
        let [a, b] = if curve_first { [0, 1] } else { [1, 0] };
        alice.answer(answers[a].0, &answers[a].1).await;
        assert!(
            alice.sessions(&peer).await.is_empty(),
            "not after one answer"
        );
        alice.answer(answers[b].0, &answers[b].1).await;

        let sessions = alice.sessions(&peer).await;
        assert_eq!(sessions.len(), 1);
        let record = sessions[0].hybrid_record().expect("a hybrid session");
        assert_eq!(record.role, pqolm::Role::Initiator);
        assert_eq!(
            record.kem_key_id,
            one_time(&peer).1.0.split_once(':').unwrap().1
        );
        assert_eq!(record.peer_curve25519, peer.curve25519());
        assert_eq!(sessions[0].algorithm().await.as_str(), pqolm::ALGORITHM);
        // Nothing missing now, and nothing more to claim.
        assert!(alice.first_claim().await.is_none());
        assert!(alice.second_claims().await.is_empty());
    }
}

#[async_test]
async fn test_the_claims_wait_for_a_pending_keys_query() {
    let peer = Peer::new().await;
    let (alice_user, alice_device) = alice();
    let (user, device) = bob();
    let machine = OlmMachine::new(alice_user, alice_device).await;
    let query = |requests: Vec<matrix_sdk_crypto::types::requests::OutgoingRequest>| {
        requests.into_iter().find_map(|r| match r.request() {
            AnyOutgoingRequest::KeysQuery(_) => Some(r.request_id().to_owned()),
            _ => None,
        })
    };
    // Our own devices' query goes out first; then the peer turns up.
    let own_query = query(machine.outgoing_requests().await.unwrap()).unwrap();
    machine
        .update_tracked_users(iter::once(user))
        .await
        .unwrap();
    let missing = {
        let machine = machine.clone();
        tokio::spawn(async move { machine.get_missing_sessions(iter::once(user)).await })
    };
    let own: ruma::api::client::keys::get_keys::v3::Response =
        ruma_response_from_json(&json!({ "device_keys": { alice_user: {} } }));
    machine
        .mark_request_as_sent(&own_query, &own)
        .await
        .unwrap();
    let peer_query = query(machine.outgoing_requests().await.unwrap()).unwrap();
    let response: ruma::api::client::keys::get_keys::v3::Response =
        ruma_response_from_json(&peer.answer);
    machine
        .mark_request_as_sent(&peer_query, &response)
        .await
        .unwrap();

    let (_, request) = missing.await.unwrap().unwrap().unwrap();
    assert_eq!(
        request.one_time_keys[user][device],
        OneTimeKeyAlgorithm::SignedCurve25519
    );
    let seconds: Vec<_> = machine
        .outgoing_requests()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|r| match r.request() {
            AnyOutgoingRequest::KeysClaim(c) => Some(c.one_time_keys[user][device].clone()),
            _ => None,
        })
        .collect();
    assert_eq!(seconds, [OneTimeKeyAlgorithm::from(KEM)]);
}

// ---- failures of the claims -------------------------------------------------------

#[async_test]
async fn test_a_first_answer_without_the_device_drops_the_pair_and_fails_the_device() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    let (first, second) = alice.claims().await;
    alice.answer(&first, &empty()).await;
    assert!(
        alice.second_claims().await.is_empty(),
        "the second claim is withdrawn"
    );
    // Answered anyway: its key is spent, and nothing comes of it.
    alice.answer(&second, &answer(&[one_time(&peer).1])).await;
    assert!(alice.sessions(&peer).await.is_empty());
    // The device is marked failed, as upstream marks one: not claimed again
    // until its back-off ends.
    assert!(alice.first_claim().await.is_none());
}

#[async_test]
async fn test_a_second_answer_without_the_device_fails_the_device_in_either_order() {
    let peer = Peer::new().await;
    for curve_first in [true, false] {
        let alice = Initiator::new(&peer).await;
        let (first, second) = alice.claims().await;
        if curve_first {
            alice.answer(&first, &answer(&[one_time(&peer).0])).await;
            alice.answer(&second, &empty()).await;
        } else {
            alice.answer(&second, &empty()).await;
            alice.answer(&first, &answer(&[one_time(&peer).0])).await;
        }
        assert!(alice.sessions(&peer).await.is_empty());
        assert!(alice.second_claims().await.is_empty());
        assert!(
            alice.first_claim().await.is_none(),
            "failed, not wedged: backing off"
        );
    }
}

#[async_test]
async fn test_invalid_answers_make_no_session_and_fail_the_device() {
    let peer = Peer::new().await;
    let (user, device) = bob();
    // The shapes upstream's own test feeds a claim, for either claim.
    let shapes = [
        json!({ "one_time_keys": {}, "failures": {} }),
        json!({ "one_time_keys": { user: {} }, "failures": {} }),
        json!({ "one_time_keys": { user: { device: {} } }, "failures": {} }),
    ];
    for shape in shapes {
        for broken_first in [true, false] {
            let alice = Initiator::new(&peer).await;
            let (first, second) = alice.claims().await;
            let bad: ClaimResponse = ruma_response_from_json(&shape);
            let (curve, kem) = one_time(&peer);
            if broken_first {
                alice.answer(&first, &bad).await;
                alice.answer(&second, &answer(&[kem])).await;
            } else {
                alice.answer(&first, &answer(&[curve])).await;
                alice.answer(&second, &bad).await;
            }
            assert!(alice.sessions(&peer).await.is_empty(), "{shape}");
            assert!(alice.first_claim().await.is_none(), "{shape}");
        }
    }
}

#[async_test]
async fn test_a_failed_server_in_the_second_answer_drops_the_pair() {
    let peer = Peer::new().await;
    let (user, _) = bob();
    let alice = Initiator::new(&peer).await;
    let (first, second) = alice.claims().await;
    alice.answer(&first, &answer(&[one_time(&peer).0])).await;
    let failed: ClaimResponse = ruma_response_from_json(&json!({
        "one_time_keys": {},
        "failures": { user.server_name(): { "errcode": "M_UNKNOWN", "error": "unreachable" } },
    }));
    alice.answer(&second, &failed).await;
    assert!(alice.sessions(&peer).await.is_empty());
    assert!(alice.second_claims().await.is_empty());
    // The server is backed off, as upstream backs off a failed server.
    assert!(alice.first_claim().await.is_none());
}

#[async_test]
async fn test_repeated_and_replayed_answers_change_nothing() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    let (first, second) = alice.claims().await;
    let (curve, kem) = one_time(&peer);
    let fallback = peer.key(CURVE, true, 0);
    alice.answer(&first, &answer(&[curve.clone()])).await;
    // A repeat with another key: the first answer stands.
    alice.answer(&first, &answer(&[fallback.clone()])).await;
    alice.answer(&second, &answer(&[kem.clone()])).await;
    let sessions = alice.sessions(&peer).await;
    assert_eq!(sessions.len(), 1);
    assert!(!sessions[0].hybrid_record().unwrap().one_time_fallback);
    // Both answers replayed after the session exists: no other session, and
    // no classical one.
    alice.answer(&first, &answer(&[fallback])).await;
    alice.answer(&second, &answer(&[kem.clone()])).await;
    alice.answer(&first, &answer(&[curve, kem])).await;
    let again = alice.sessions(&peer).await;
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].session_id(), sessions[0].session_id());
}

#[async_test]
async fn test_a_new_call_supersedes_unanswered_claims() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    // Two calls before any answer, as two concurrent callers would make.
    let (old_first, old_second) = alice.claims().await;
    let (new_first, request) = alice.first_claim().await.unwrap();
    assert!(!request.one_time_keys.is_empty());
    let seconds = alice.second_claims().await;
    assert_eq!(
        seconds.len(),
        1,
        "only the newer second claim is handed out"
    );
    let new_second = seconds[0].0.clone();
    assert_ne!(new_second, old_second);

    // The older call's answers make nothing, not even mixed with the newer.
    let (curve, kem) = one_time(&peer);
    alice.answer(&old_first, &answer(&[curve.clone()])).await;
    alice.answer(&new_second, &answer(&[kem])).await;
    alice
        .answer(&old_second, &answer(&[peer.key(KEM, false, 1)]))
        .await;
    assert!(alice.sessions(&peer).await.is_empty());
    alice
        .answer(&new_first, &answer(&[peer.key(CURVE, false, 1)]))
        .await;
    assert_eq!(alice.sessions(&peer).await.len(), 1);
}

#[async_test]
async fn test_an_unanswered_first_claim_does_not_wedge_the_device() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    let (_, second) = alice.claims().await;
    // The second claim's answer arrives; the first claim's never does.
    alice.answer(&second, &answer(&[one_time(&peer).1])).await;
    // The next call claims the device again, both kinds.
    let (first, second) = alice.claims().await;
    let (curve, kem) = (peer.key(CURVE, false, 1), peer.key(KEM, false, 1));
    alice.answer(&first, &answer(&[curve])).await;
    alice.answer(&second, &answer(&[kem])).await;
    assert_eq!(alice.sessions(&peer).await.len(), 1);
}

#[async_test]
async fn test_a_device_waiting_for_its_second_answer_is_not_claimed_again() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    let (first, second) = alice.claims().await;
    alice.answer(&first, &answer(&[one_time(&peer).0])).await;
    assert!(alice.first_claim().await.is_none());
    // The pair survives that call; its second claim, handed out once, is
    // not handed out again but still pairs.
    assert!(alice.second_claims().await.is_empty());
    alice.answer(&second, &answer(&[one_time(&peer).1])).await;
    assert_eq!(alice.sessions(&peer).await.len(), 1);
}

// ---- the session and what it sends -----------------------------------------------

#[async_test]
async fn test_a_session_from_real_claimed_objects_in_all_four_flag_combinations() {
    let peer = Peer::new().await;
    for (n, (last_resort, fallback)) in [(false, false), (true, false), (false, true), (true, true)]
        .into_iter()
        .enumerate()
    {
        let alice = Initiator::new(&peer).await;
        let (first, second) = alice.claims().await;
        let curve = peer.key(CURVE, fallback, if fallback { 0 } else { n });
        let kem = peer.key(KEM, last_resort, if last_resort { 0 } else { n });
        assert_eq!(curve.1.get("fallback").is_some(), fallback);
        assert_eq!(kem.1.get("fallback").is_some(), last_resort);
        alice.answer(&first, &answer(&[curve])).await;
        alice.answer(&second, &answer(&[kem.clone()])).await;
        let sessions = alice.sessions(&peer).await;
        let record = sessions[0].hybrid_record().unwrap();
        assert_eq!(
            (record.kem_last_resort, record.one_time_fallback),
            (last_resort, fallback)
        );
        assert_eq!(sessions[0].created_using_fallback_key, fallback);

        let content = json!({ "body": format!("combination {n}") });
        let sent = alice.send(&content).await.unwrap();
        assert_eq!(sent["algorithm"], pqolm::ALGORITHM);
        let mut responder = peer.responder().await;
        let inbound = responder.accept(&alice.device_keys, &sent).unwrap();
        assert_eq!(
            payload(&inbound.plaintext),
            (content, EVENT_TYPE.to_owned())
        );
        assert_eq!(
            (
                inbound.record.kem_last_resort,
                inbound.record.one_time_fallback
            ),
            (last_resort, fallback)
        );
        assert_eq!(inbound.record.kem_key_id, kem.0.split_once(':').unwrap().1);
        assert_eq!(inbound.session.session_id(), sessions[0].session_id());
    }
}

#[async_test]
async fn test_x_kem_goes_with_every_pre_key_message_across_a_restart_and_none_after_a_reply() {
    let peer = Peer::new().await;
    let mut alice = established(&peer).await;
    let stored = alice.sessions(&peer).await[0].clone();
    let ct = stored
        .hybrid_record()
        .unwrap()
        .kem_ciphertext
        .clone()
        .unwrap();
    let kid = stored.hybrid_record().unwrap().kem_key_id.clone();

    let mut sent = vec![];
    for n in 0..2 {
        sent.push(alice.send(&json!({ "n": n })).await.unwrap());
    }
    alice.restart().await;
    sent.push(alice.send(&json!({ "n": 2 })).await.unwrap());
    let ct_b64 = vodozemac::base64_encode(&ct);
    for content in &sent {
        assert_eq!(
            content["x.kem"],
            json!({ "key_id": kid, "ciphertext": ct_b64 })
        );
        let message = content["ciphertext"][peer.curve25519().to_base64()].clone();
        assert_eq!(message["type"], 0, "a pre-key message");
    }
    // The stored record still holds `CT`.
    let stored = alice.sessions(&peer).await.remove(0);
    assert_eq!(
        stored.hybrid_record().unwrap().kem_ciphertext.as_ref(),
        Some(&ct)
    );

    // The responder accepts the first and opens the rest.
    let mut responder = peer.responder().await;
    let mut inbound = responder.accept(&alice.device_keys, &sent[0]).unwrap();
    assert_eq!(payload(&inbound.plaintext).0, json!({ "n": 0 }));
    for (n, content) in sent.iter().enumerate().skip(1) {
        let body = &content["ciphertext"][peer.curve25519().to_base64()];
        let message = OlmMessage::from_parts(
            0,
            &vodozemac::base64_decode(body["body"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        let plaintext = inbound.session.decrypt(&message).unwrap();
        assert_eq!(payload(&plaintext).0, json!({ "n": n }));
    }

    // A reply, decrypted on the stored session and saved: `CT` is forgotten,
    // and the next message is a normal one without `x.kem`.
    let reply = inbound.session.encrypt("reply").unwrap();
    let mut session = stored;
    assert_eq!(session.decrypt(&reply).await.unwrap(), "reply");
    assert_eq!(session.hybrid_record().unwrap().kem_ciphertext, None);
    let changes = Changes {
        sessions: vec![session],
        ..Default::default()
    };
    alice.store.save_changes(changes).await.unwrap();
    alice.restart().await;
    let normal = alice.send(&json!({ "n": 3 })).await.unwrap();
    assert!(normal.get("x.kem").is_none());
    let body = &normal["ciphertext"][peer.curve25519().to_base64()];
    assert_eq!(body["type"], 1);
    let message = OlmMessage::from_parts(
        1,
        &vodozemac::base64_decode(body["body"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        payload(&inbound.session.decrypt(&message).unwrap()).0,
        json!({ "n": 3 })
    );
    let stored = alice.sessions(&peer).await.remove(0);
    assert_eq!(stored.hybrid_record().unwrap().kem_ciphertext, None);
    let pickle = serde_json::to_value(stored.pickle().await).unwrap();
    assert!(pickle["hybrid_record"].get("kem_ciphertext").is_none());
}

/// What a homeserver could hand out in place of the peer's own objects, each
/// refused by the session set-up crate's check named beside it.
async fn refused_answers(
    peer: &Peer,
) -> Vec<(&'static str, (String, Value), (String, Value), pqolm::Error)> {
    let (user, device) = bob();
    let ((curve_id, curve), (kem_id, kem)) = one_time(peer);
    let kid = kem_id.split_once(':').unwrap().1.to_owned();
    let other = vodozemac::olm::Account::new();
    let by_other =
        |o: &Value| pqolm::sign_object(&other, user.as_str(), device.as_str(), o.clone()).unwrap();
    let edited = |o: &Value, member: &str, value: Value| {
        let mut o = o.clone();
        o[member] = value;
        o
    };
    let zero_key = vodozemac::base64_encode([0u8; 32]);
    let kem_key = |bytes: Vec<u8>| vodozemac::base64_encode(bytes);
    let key_len = pqolm::KEM_PUBLIC_LEN;
    vec![
        (
            "a Curve25519 key whose signature no longer covers it",
            (
                curve_id.clone(),
                edited(&curve, "key", peer.key(CURVE, false, 1).1["key"].clone()),
            ),
            (kem_id.clone(), kem.clone()),
            pqolm::Error::BadSignature("one-time key"),
        ),
        (
            "a prekey whose signature no longer covers it",
            (curve_id.clone(), curve.clone()),
            (kem_id.clone(), edited(&kem, "fallback", json!(true))),
            pqolm::Error::BadSignature("kem prekey"),
        ),
        (
            "a Curve25519 key signed by another device's key",
            (curve_id.clone(), by_other(&curve)),
            (kem_id.clone(), kem.clone()),
            pqolm::Error::BadSignature("one-time key"),
        ),
        (
            "a prekey signed by another device's key",
            (curve_id.clone(), curve.clone()),
            (kem_id.clone(), by_other(&kem)),
            pqolm::Error::BadSignature("kem prekey"),
        ),
        (
            "a prekey handed out under another id",
            (curve_id.clone(), curve.clone()),
            (format!("{KEM}:{kid}x"), kem.clone()),
            pqolm::Error::PrekeyFieldMismatch("key_id"),
        ),
        (
            "a prekey made for another device",
            (curve_id.clone(), curve.clone()),
            (
                kem_id.clone(),
                peer.sign(edited(&kem, "device_id", json!("OTHERDEVICE")))
                    .await,
            ),
            pqolm::Error::PrekeyFieldMismatch("device_id"),
        ),
        (
            "a signed Curve25519 key offered as the prekey",
            (curve_id.clone(), curve.clone()),
            (format!("{KEM}:{kid}"), peer.key(CURVE, false, 1).1),
            pqolm::Error::Malformed("a required string member is missing"),
        ),
        (
            "a prekey of the wrong length",
            (curve_id.clone(), curve.clone()),
            (
                kem_id.clone(),
                peer.sign(edited(&kem, "key", kem_key(vec![7; key_len - 1]).into()))
                    .await,
            ),
            pqolm::Error::InvalidKemKey,
        ),
        (
            "a prekey failing the modulus check",
            (curve_id.clone(), curve.clone()),
            (
                kem_id.clone(),
                peer.sign(edited(&kem, "key", kem_key(vec![0xff; key_len]).into()))
                    .await,
            ),
            pqolm::Error::InvalidKemKey,
        ),
        (
            "an all-zero Curve25519 key",
            (
                curve_id.clone(),
                peer.sign(edited(&curve, "key", zero_key.into())).await,
            ),
            (kem_id.clone(), kem.clone()),
            pqolm::Error::NonContributory,
        ),
    ]
}

#[async_test]
async fn test_every_refusal_makes_no_session_and_fails_the_device() {
    let peer = Peer::new().await;
    let (user, device) = bob();
    let device_json = peer.device_keys.to_string();
    let verified =
        pqolm::VerifiedDevice::from_signed_json(&device_json, user.as_str(), device.as_str())
            .unwrap();
    for (name, (curve_id, curve), (kem_id, kem), expected) in refused_answers(&peer).await {
        // The crate's own check refuses it so, directly.
        let kid = kem_id.split_once(':').unwrap().1;
        let checked = pqolm::CurveOneTimeKey::from_signed_json(&curve.to_string(), &verified)
            .and_then(|otk| {
                Ok((
                    otk,
                    pqolm::KemPrekey::from_signed_json(&kem.to_string(), kid, &verified)?,
                ))
            })
            .and_then(|(otk, kem)| {
                let account = vodozemac::olm::Account::new();
                pqolm::create_outbound(&account, "@a:x", "A", &verified, &otk, &kem).map(|_| ())
            });
        assert_eq!(checked.unwrap_err(), expected, "{name}");

        // Through the claims: no session, and the device marked failed.
        let alice = Initiator::new(&peer).await;
        let (first, second) = alice.claims().await;
        alice.answer(&first, &answer(&[(curve_id, curve)])).await;
        alice.answer(&second, &answer(&[(kem_id, kem)])).await;
        assert!(alice.sessions(&peer).await.is_empty(), "{name}");
        assert!(alice.first_claim().await.is_none(), "{name}: failed");
        let missing = alice.send(&json!({})).await.unwrap_err();
        assert!(matches!(missing, OlmError::MissingSession), "{name}");
    }

    // Two Curve25519 keys in one answer are refused as well.
    let alice = Initiator::new(&peer).await;
    let (first, second) = alice.claims().await;
    let two = [peer.key(CURVE, false, 0), peer.key(CURVE, false, 1)];
    alice.answer(&first, &answer(&two)).await;
    alice.answer(&second, &answer(&[one_time(&peer).1])).await;
    assert!(alice.sessions(&peer).await.is_empty());
    assert!(alice.first_claim().await.is_none());
}

// ---- which session a device is sent to on -----------------------------------------

#[async_test]
async fn test_a_classical_session_is_never_chosen_for_a_hybrid_device() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    // A classical session with the peer's device, newer than anything else.
    let account = alice.store.load_account().await.unwrap().unwrap();
    let ((_, curve), _) = one_time(&peer);
    let otk = Curve25519PublicKey::from_base64(curve["key"].as_str().unwrap()).unwrap();
    let mut classical = account
        .create_outbound_session_helper(
            SessionConfig::version_1(),
            peer.curve25519(),
            otk,
            false,
            account.device_keys(),
        )
        .unwrap();
    classical.creation_time = ruma::SecondsSinceUnixEpoch(UInt::MAX);
    let before = serde_json::to_string(&classical.pickle().await).unwrap();
    let changes = Changes {
        sessions: vec![classical.clone()],
        ..Default::default()
    };
    alice.store.save_changes(changes).await.unwrap();
    let mut alice = alice;
    alice.restart().await;

    // It neither counts as a session nor carries anything.
    let missing = alice.send(&json!({})).await.unwrap_err();
    assert!(matches!(missing, OlmError::MissingSession));
    let (first, second) = alice.claims().await;
    alice
        .answer(&first, &answer(&[peer.key(CURVE, false, 1)]))
        .await;
    alice
        .answer(&second, &answer(&[peer.key(KEM, false, 1)]))
        .await;
    let sent = alice.send(&json!({ "body": "hybrid" })).await.unwrap();
    assert_eq!(sent["algorithm"], pqolm::ALGORITHM);
    let sessions = alice.sessions(&peer).await;
    assert_eq!(sessions.len(), 2);
    let kept = sessions
        .iter()
        .find(|s| s.session_id() == classical.session_id())
        .unwrap();
    assert_eq!(serde_json::to_string(&kept.pickle().await).unwrap(), before);
}

// ---- every route to a claim, and its bounds ---------------------------------------

/// Our own second device, which lists the hybrid algorithm.
fn alice2() -> (&'static UserId, &'static DeviceId) {
    (user_id!("@alice:localhost"), device_id!("ALICE2"))
}

/// A normal message of the hybrid protocol, as if from `peer`'s identity
/// key, that no session decrypts: what a homeserver can inject to make a session look
/// wedged.
async fn feed_wedging_message(alice: &Initiator, peer: &Peer) {
    let a = vodozemac::olm::Account::new();
    let mut b = vodozemac::olm::Account::new();
    b.generate_one_time_keys(1);
    let otk = *b.one_time_keys().values().next().unwrap();
    let mut s = a
        .create_outbound_session(SessionConfig::version_1(), b.curve25519_key(), otk)
        .unwrap();
    let OlmMessage::PreKey(m) = s.encrypt("x").unwrap() else {
        panic!()
    };
    let config = SessionConfig::version_1();
    let mut r = b
        .create_inbound_session(config, a.curve25519_key(), &m)
        .unwrap()
        .session;
    let OlmMessage::Normal(n) = r.encrypt("y").unwrap() else {
        panic!()
    };
    let own = alice.machine.identity_keys().curve25519;
    let content =
        pqolm::event::content(&peer.curve25519(), &own, &OlmMessage::Normal(n), None).unwrap();
    sync(
        &alice.machine,
        json!({ "sender": peer.ids.0, "type": "m.room.encrypted", "content": content }),
    )
    .await;
}

/// A sync that carries the to-device `event`.
async fn sync(machine: &OlmMachine, event: Value) {
    let lists = ruma::api::client::sync::sync_events::DeviceLists::new();
    let changes = matrix_sdk_crypto::EncryptionSyncChanges {
        to_device_events: vec![serde_json::from_value(event).unwrap()],
        changed_devices: &lists,
        one_time_keys_counts: &BTreeMap::new(),
        unused_fallback_keys: None,
        next_batch_token: None,
    };
    let settings = matrix_sdk_crypto::DecryptionSettings {
        sender_device_trust_requirement: matrix_sdk_crypto::TrustRequirement::Untrusted,
    };
    machine
        .receive_sync_changes(changes, &settings)
        .await
        .unwrap();
}

/// One round of a client's key claims for `peer`'s device, as a room-key
/// share and the requests loop make them: the claim `get_missing_sessions`
/// returns and every claim `outgoing_requests` hands out, each answered
/// with `peer`'s `n`th one-time object of the kind it names (or with
/// `objects`, Curve25519 then ML-KEM). Returns how many claims of each kind
/// named the device.
async fn claim_round(
    alice: &Initiator,
    peer: &Peer,
    n: usize,
    objects: Option<&((String, Value), (String, Value))>,
) -> (usize, usize) {
    let (user, device) = peer.ids;
    let mut claims: Vec<_> = alice
        .machine
        .get_missing_sessions(iter::once(user))
        .await
        .unwrap()
        .into_iter()
        .collect();
    claims.extend(alice.second_claims().await);
    let (mut curves, mut kems, mut answers) = (0, 0, vec![]);
    for (id, request) in claims {
        let Some(algorithm) = request.one_time_keys.get(user).and_then(|d| d.get(device)) else {
            continue;
        };
        let object = if *algorithm == OneTimeKeyAlgorithm::SignedCurve25519 {
            curves += 1;
            objects.map_or_else(|| peer.key(CURVE, false, n), |o| o.0.clone())
        } else {
            assert_eq!(algorithm.as_str(), KEM);
            kems += 1;
            objects.map_or_else(|| peer.key(KEM, false, n), |o| o.1.clone())
        };
        answers.push((id, answer_for(peer.ids, &[object])));
    }
    for (id, response) in answers {
        alice.answer(&id, &response).await;
    }
    (curves, kems)
}

/// `rounds` rounds of claims: the claims of each kind made in all.
async fn claim_rounds(
    alice: &Initiator,
    peer: &Peer,
    rounds: std::ops::Range<usize>,
) -> (usize, usize) {
    let mut total = (0, 0);
    for n in rounds {
        let (curves, kems) = claim_round(alice, peer, n, None).await;
        total = (total.0 + curves, total.1 + kems);
    }
    total
}

#[async_test]
async fn test_a_wedged_hybrid_session_costs_one_pair_of_keys_and_is_replaced() {
    let peer = Peer::new().await;
    let mut alice = established(&peer).await;
    let mut old = alice.sessions(&peer).await.remove(0);
    // Older than the unwedging interval.
    old.creation_time = ruma::SecondsSinceUnixEpoch(UInt::new(1).unwrap());
    let changes = Changes {
        sessions: vec![old.clone()],
        ..Default::default()
    };
    alice.store.save_changes(changes).await.unwrap();
    alice.restart().await;

    // A forged message in every round, as a homeserver can inject.
    let mut total = (0, 0);
    for n in 1..9 {
        feed_wedging_message(&alice, &peer).await;
        let (curves, kems) = claim_round(&alice, &peer, n, None).await;
        total = (total.0 + curves, total.1 + kems);
    }
    assert_eq!(total, (1, 1), "one pair of the peer's keys, then none");
    let sessions = alice.sessions(&peer).await;
    assert_eq!(sessions.len(), 2);
    let new = sessions
        .iter()
        .find(|s| s.session_id() != old.session_id())
        .unwrap();
    let record = new.hybrid_record().expect("a hybrid session replaces it");
    assert_eq!(
        record.kem_key_id,
        peer.key(KEM, false, 1).0.split_once(':').unwrap().1
    );
    // The new session is the one sent on.
    let sent = alice.send(&json!({})).await.unwrap();
    assert_eq!(sent["x.kem"]["key_id"], record.kem_key_id.as_str());
}

#[async_test]
async fn test_a_secret_request_from_our_own_hybrid_device_gets_one_pair_and_its_secret() {
    let own = Peer::of(alice2()).await;
    let (user, device) = alice2();
    let alice = Initiator::with_devices(vec![own.data()], &json!({})).await;
    // Our own device, signed by our own verified identity.
    let ours = trust::cross_sign(&alice.machine).await;
    trust::sign_own(&alice.machine, &ours, device).await;
    let theirs = alice
        .machine
        .get_device(user, device, None)
        .await
        .unwrap()
        .unwrap();
    theirs
        .set_local_trust(matrix_sdk_crypto::LocalTrust::Verified)
        .await
        .unwrap();
    let request = json!({
        "sender": user,
        "type": "m.secret.request",
        "content": {
            "action": "request",
            "name": "m.cross_signing.master",
            "requesting_device_id": device,
            "request_id": "secret",
        }
    });
    sync(&alice.machine, request).await;

    assert_eq!(
        claim_rounds(&alice, &own, 0..6).await,
        (1, 1),
        "one pair, then none"
    );
    let sessions = alice.sessions(&own).await;
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].hybrid_record().is_some());
    // The queued request is served on the new session.
    let requests = alice.machine.outgoing_requests().await.unwrap();
    let secret = requests.iter().find_map(|r| match r.request() {
        AnyOutgoingRequest::ToDeviceRequest(t)
            if t.event_type.to_string() == "m.room.encrypted" =>
        {
            Some(
                t.messages[user]
                    .values()
                    .next()
                    .unwrap()
                    .json()
                    .get()
                    .to_owned(),
            )
        }
        _ => None,
    });
    let secret: Value = serde_json::from_str(&secret.expect("the secret, sent")).unwrap();
    assert_eq!(secret["algorithm"], pqolm::ALGORITHM);
}

#[async_test]
async fn test_a_device_that_keeps_failing_is_claimed_only_at_its_back_off() {
    let peer = Peer::new().await;
    let alice = Initiator::new(&peer).await;
    let refused = refused_answers(&peer).await;
    let (_, curve, kem, error) = &refused[0];
    assert!(matches!(error, pqolm::Error::BadSignature(_)), "{error:?}");
    let bad = (curve.clone(), kem.clone());
    let mut total = (0, 0);
    for n in 0..12 {
        let (curves, kems) = claim_round(&alice, &peer, n, Some(&bad)).await;
        total = (total.0 + curves, total.1 + kems);
    }
    assert_eq!(total, (1, 1), "claimed once, then backed off");
    assert!(alice.sessions(&peer).await.is_empty());
}

#[async_test]
async fn test_answers_no_claim_asked_for_make_no_classical_session() {
    let peer = Peer::new().await;
    let (curve, kem) = one_time(&peer);
    // A Curve25519 key alone: refused, and the device fails.
    let alice = Initiator::new(&peer).await;
    alice
        .answer(&ruma::TransactionId::new(), &answer(&[curve.clone()]))
        .await;
    assert!(alice.sessions(&peer).await.is_empty());
    assert!(alice.first_claim().await.is_none(), "backed off");
    // Both objects of the device, unasked: they pass the same checks as an
    // answer to our claims would, and make a hybrid session.
    let alice = Initiator::new(&peer).await;
    alice
        .answer(
            &ruma::TransactionId::new(),
            &answer(&[curve.clone(), kem.clone()]),
        )
        .await;
    let sessions = alice.sessions(&peer).await;
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].hybrid_record().is_some());
    // The two kinds swapped between the answers: the pair holds both.
    let alice = Initiator::new(&peer).await;
    let (first, second) = alice.claims().await;
    alice.answer(&first, &answer(&[kem])).await;
    alice.answer(&second, &answer(&[curve])).await;
    assert!(alice.sessions(&peer).await[0].hybrid_record().is_some());
    // Reusable objects in the one-time slots: the record says so.
    let alice = Initiator::new(&peer).await;
    let (first, second) = alice.claims().await;
    alice
        .answer(&first, &answer(&[peer.key(CURVE, true, 0)]))
        .await;
    alice
        .answer(&second, &answer(&[peer.key(KEM, true, 0)]))
        .await;
    let sessions = alice.sessions(&peer).await;
    let record = sessions[0].hybrid_record().unwrap();
    assert!(record.one_time_fallback && record.kem_last_resort);
}

#[async_test]
async fn test_a_hybrid_session_that_lost_its_ct_before_a_reply_is_replaced() {
    let peer = Peer::new().await;
    let mut alice = established(&peer).await;
    let mut pickle = alice.sessions(&peer).await.remove(0).pickle().await;
    pickle.hybrid_record.as_mut().unwrap().kem_ciphertext = None;
    let keys = alice
        .store
        .load_account()
        .await
        .unwrap()
        .unwrap()
        .device_keys();
    let broken = Session::from_pickle(keys, pickle).unwrap();
    let changes = Changes {
        sessions: vec![broken],
        ..Default::default()
    };
    alice.store.save_changes(changes).await.unwrap();
    alice.restart().await;

    // Not sent on, and not counted as the device's session.
    let missing = alice.send(&json!({})).await.unwrap_err();
    assert!(matches!(missing, OlmError::MissingSession), "{missing:?}");
    let (first, second) = alice.claims().await;
    alice
        .answer(&first, &answer(&[peer.key(CURVE, false, 1)]))
        .await;
    alice
        .answer(&second, &answer(&[peer.key(KEM, false, 1)]))
        .await;
    let sent = alice.send(&json!({})).await.unwrap();
    assert!(sent.get("x.kem").is_some());
}

#[async_test]
async fn test_the_first_message_after_a_restart_carries_x_kem() {
    let peer = Peer::new().await;
    let mut alice = established(&peer).await;
    alice.restart().await;
    let sent = alice.send(&json!({ "n": 0 })).await.unwrap();
    let stored = alice.sessions(&peer).await.remove(0);
    let record = stored.hybrid_record().unwrap();
    let ct = vodozemac::base64_encode(record.kem_ciphertext.as_ref().unwrap());
    assert_eq!(
        sent["x.kem"],
        json!({ "key_id": record.kem_key_id, "ciphertext": ct })
    );
    let inbound = peer
        .responder()
        .await
        .accept(&alice.device_keys, &sent)
        .unwrap();
    assert_eq!(payload(&inbound.plaintext).0, json!({ "n": 0 }));
}
