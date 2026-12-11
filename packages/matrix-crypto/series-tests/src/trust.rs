//! Cross-signing for the series' tests. With the feature on, a device is
//! sent to, and its messages accepted, only when its owner's cross-signing
//! identity signs it, and that identity is our own verified one or another
//! user's with no unacknowledged change (SPEC 1). These helpers give a
//! machine a cross-signing identity and show it to other machines as a
//! homeserver's `/keys/query` answer would.

use matrix_sdk_crypto::{DeviceData, OlmMachine, types::DeviceKeys};
use matrix_sdk_test::ruma_response_from_json;
use ruma::{DeviceId, TransactionId, UserId, api::client::keys::get_keys::v3::Response as KeysQueryResponse};
use serde_json::{Value, json};

/// Makes a cross-signing identity for `machine`'s user (a new one each
/// call), shows it to the machine itself, which then holds its own identity
/// as verified, and returns the `/keys/query` answer that shows the identity
/// and the machine's device, signed by it, to anyone.
pub(crate) async fn cross_sign(machine: &OlmMachine) -> Value {
    let requests = machine.bootstrap_cross_signing(true).await.unwrap();
    let keys = requests.upload_signing_keys_req;
    let (user, device) = (machine.user_id(), machine.device_id());
    let upload = serde_json::to_value(&requests.upload_signatures_req.signed_keys).unwrap();
    let signed = signed(machine, upload, user, device).await;
    // Our other devices as the store holds them: an answer that left them
    // out would delete them.
    let mut devices = serde_json::Map::new();
    for other in machine.get_user_devices(user, None).await.unwrap().devices() {
        let keys = serde_json::to_value(other.as_device_keys()).unwrap();
        devices.insert(other.device_id().to_string(), keys);
    }
    devices.insert(device.to_string(), signed);
    let answer = json!({
        "device_keys": { user: devices },
        "master_keys": { user: keys.master_key },
        "self_signing_keys": { user: keys.self_signing_key },
        "user_signing_keys": { user: keys.user_signing_key },
    });
    learn(machine, &answer).await;
    answer
}

/// Shows `answer` (or several merged with `merge`) to `machine` as the
/// answer to a `/keys/query` of its own.
pub(crate) async fn learn(machine: &OlmMachine, answer: &Value) {
    let response: KeysQueryResponse = ruma_response_from_json(answer);
    machine.mark_request_as_sent(&TransactionId::new(), &response).await.unwrap();
}

/// The cross-signing identity alone of `answer`, without its devices: for a
/// store that is given its devices otherwise.
pub(crate) fn identity_only(answer: &Value) -> Value {
    let mut answer = answer.clone();
    answer.as_object_mut().unwrap().remove("device_keys");
    answer
}

/// Several `/keys/query` answers as one.
pub(crate) fn merge(answers: &[&Value]) -> Value {
    let mut out = json!({});
    for answer in answers {
        for (section, users) in answer.as_object().unwrap() {
            let into = out.as_object_mut().unwrap().entry(section).or_insert(json!({}));
            for (user, value) in users.as_object().unwrap() {
                match (into.get_mut(user), value) {
                    (Some(Value::Object(have)), Value::Object(add)) if section == "device_keys" => {
                        have.extend(add.clone())
                    }
                    _ => {
                        into[user] = value.clone();
                    }
                }
            }
        }
    }
    out
}

/// The device `device` of `answer`, as a store holds it.
pub(crate) fn device(answer: &Value, user: &str, device: &str) -> DeviceData {
    let keys: DeviceKeys =
        serde_json::from_value(answer["device_keys"][user][device].clone()).unwrap();
    DeviceData::try_from(&keys).unwrap()
}

/// Signs our own device `device`, which `machine`'s store holds, with the
/// self-signing key of the identity `own` (from `cross_sign` on `machine`),
/// shows the result to the machine, and returns the merged answer.
pub(crate) async fn sign_own(machine: &OlmMachine, own: &Value, device: &DeviceId) -> Value {
    let user = machine.user_id();
    let data = machine.get_device(user, device, None).await.unwrap().unwrap();
    let upload = serde_json::to_value(&data.verify().await.unwrap().signed_keys).unwrap();
    let signed = signed(machine, upload, user, device).await;
    let answer = merge(&[own, &json!({ "device_keys": { user: { device: signed } } })]);
    learn(machine, &answer).await;
    answer
}

/// The keys of `device`, as `machine` holds them, with the signatures the
/// upload `upload` adds: what a homeserver hands out after the upload.
async fn signed(machine: &OlmMachine, upload: Value, user: &UserId, device: &DeviceId) -> Value {
    let data = machine.get_device(user, device, None).await.unwrap().unwrap();
    let mut keys = serde_json::to_value(data.as_device_keys()).unwrap();
    let added = upload[user.as_str()][device.as_str()]["signatures"][user.as_str()].clone();
    let have = keys["signatures"][user.as_str()].as_object_mut().unwrap();
    have.extend(added.as_object().unwrap().clone());
    keys
}

// ---- the rule (SPEC 1) ------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use matrix_sdk_crypto::{
        CollectStrategy, LocalTrust, OlmError, SessionRecipientCollectionError, store::MemoryStore,
    };
    use matrix_sdk_test::async_test;
    use ruma::{device_id, events::secret::request::SecretName};
    use serde_json::json;

    use super::*;
    use crate::{
        hybrid_room::{session_of, share_with},
        responder::{
            Dev, alice_ids, answer, bob_ids, claim, introduce, pair, reads, room_message, send,
            sessions, sync,
        },
    };

    /// Bob's second device, signed by his identity, which Alice knows only
    /// unsigned (her key query ran before the signature).
    async fn second_device_unsigned_for(alice: &Dev, bob: &Dev) -> Dev {
        let bob2 = bob.own((bob_ids().0, device_id!("BOB2")), MemoryStore::new()).await;
        crate::responder::learn(&bob2.machine, alice).await;
        let keys = &bob2.upload["device_keys"];
        let unsigned = json!({ "device_keys": { bob_ids().0: { "BOB2": keys } } });
        learn(&alice.machine, &merge(&[&bob.answer, &unsigned])).await;
        bob2
    }

    /// Whether `from` can send `to` a to-device event.
    async fn sends(from: &Dev, to: &Dev) -> bool {
        let device = from.machine.get_device(to.ids.0, to.ids.1, None).await.unwrap().unwrap();
        let raw = device
            .encrypt_event_raw("org.example.ping", &json!({}), CollectStrategy::AllDevices)
            .await;
        match raw {
            Ok(_) => true,
            Err(OlmError::MissingSession) => false,
            Err(e) => panic!("{e:?}"),
        }
    }

    /// Whether `to` takes a room key from `from`: it reads `from`'s message.
    async fn hears(from: &Dev, to: &Dev, body: &str) -> bool {
        let shared = share_with(from, &[to.ids.0]).await;
        if let Some(key) = shared.keys.get(to.ids.1) {
            sync(&to.machine, &[key.clone()]).await;
        }
        reads(&to.machine, &room_message(from, body).await, body).await
    }

    fn changed_identity(e: Result<impl std::fmt::Debug, OlmError>, user: &UserId) {
        let Err(OlmError::SessionRecipientCollectionError(
            SessionRecipientCollectionError::VerifiedUserChangedIdentity(users),
        )) = e
        else {
            panic!("not refused for a changed identity: {e:?}")
        };
        assert_eq!(users, [user.to_owned()]);
    }

    /// Another user's identity, pinned at first sight, changes: nothing is
    /// sent to that user, as a room key or to-device, and nothing from them
    /// is taken, until the change is acknowledged (upstream's pin API).
    #[async_test]
    async fn test_a_changed_identity_blocks_both_ways_until_it_is_pinned() {
        let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
        claim(&bob, &alice, (false, false), 0).await;
        assert!(hears(&alice, &bob, "pinned").await);
        assert!(hears(&bob, &alice, "pinned").await);

        // Bob's new identity, shown to Alice.
        let new = cross_sign(&bob.machine).await;
        learn(&alice.machine, &new).await;
        let identity = alice.machine.get_identity(bob.ids.0, None).await.unwrap().unwrap();
        let other = identity.other().unwrap();
        assert!(other.identity_needs_user_approval());

        let settings = matrix_sdk_crypto::EncryptionSettings::default();
        let refused =
            alice.machine.share_room_key(crate::responder::room(), [bob.ids.0].into_iter(), settings).await;
        changed_identity(refused, bob.ids.0);
        assert!(!sends(&alice, &bob).await, "no to-device either");
        let from_bob = send(&bob, &alice, "org.example.ping", json!({})).await;
        assert!(sync(&alice.machine, &[from_bob]).await.is_empty(), "held");
        assert!(sync(&alice.machine, &[]).await.is_empty(), "while unacknowledged");

        other.pin_current_master_key().await.unwrap();
        assert_eq!(sync(&alice.machine, &[]).await, ["org.example.ping"], "then taken");
        assert!(sends(&alice, &bob).await);
        assert!(hears(&alice, &bob, "acknowledged").await);
        let from_bob = send(&bob, &alice, "org.example.ping", json!({})).await;
        assert_eq!(sync(&alice.machine, &[from_bob]).await, ["org.example.ping"]);
    }

    /// Another user's identity that we verified changes: blocked as above,
    /// until the verification is withdrawn (upstream's withdraw API).
    #[async_test]
    async fn test_a_verified_identity_that_changes_blocks_until_withdrawn() {
        let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
        let identity = alice.machine.get_identity(bob.ids.0, None).await.unwrap().unwrap();
        let request = identity.other().unwrap().verify().await.unwrap();
        // The homeserver's answer after Alice's signature upload.
        let signed = serde_json::to_value(&request.signed_keys).unwrap();
        let (_, master) =
            signed[bob.ids.0.as_str()].as_object().unwrap().iter().next().unwrap();
        let mut answer = bob.answer.clone();
        answer["master_keys"][bob.ids.0.as_str()] = master.clone();
        learn(&alice.machine, &answer).await;
        let identity = alice.machine.get_identity(bob.ids.0, None).await.unwrap().unwrap();
        assert!(identity.is_verified());
        assert!(sends(&alice, &bob).await);

        learn(&alice.machine, &cross_sign(&bob.machine).await).await;
        let identity = alice.machine.get_identity(bob.ids.0, None).await.unwrap().unwrap();
        let other = identity.other().unwrap();
        assert!(other.has_verification_violation());
        let settings = matrix_sdk_crypto::EncryptionSettings::default();
        let refused =
            alice.machine.share_room_key(crate::responder::room(), [bob.ids.0].into_iter(), settings).await;
        changed_identity(refused, bob.ids.0);
        assert!(!sends(&alice, &bob).await);
        // Pinning the new identity is not enough while the verification
        // stands (`was_previously_verified`).
        other.pin_current_master_key().await.unwrap();
        assert!(!other.identity_needs_user_approval() && other.has_verification_violation());
        assert!(!sends(&alice, &bob).await, "not after a pin alone");
        claim(&bob, &alice, (false, false), 0).await;
        let from_bob = send(&bob, &alice, "org.example.ping", json!({})).await;
        assert!(sync(&alice.machine, &[from_bob]).await.is_empty(), "nor heard");

        other.withdraw_verification().await.unwrap();
        assert!(sends(&alice, &bob).await);
        assert!(hears(&alice, &bob, "withdrawn").await);
    }

    /// Our own devices: trusted only when our own identity is verified and
    /// signs them. A second device that has not verified our identity
    /// neither sends to the first nor takes what it sends; once verified,
    /// it does both.
    #[async_test]
    async fn test_own_devices_need_our_verified_identity() {
        let first = Dev::new(alice_ids()).await;
        let second = first
            .own_unverified((alice_ids().0, device_id!("ALICE2")), MemoryStore::new())
            .await;
        for dev in [&first, &second] {
            learn(&dev.machine, &merge(&[&first.answer, &second.answer])).await;
        }
        claim(&first, &second, (false, false), 0).await;
        let missing = second.machine.get_missing_sessions([alice_ids().0].into_iter()).await;
        assert!(missing.unwrap().is_none(), "no claim before it verified our identity");
        assert!(!sends(&second, &first).await, "nothing sent either");
        let from_first = send(&first, &second, "org.example.ping", json!({})).await;
        assert!(sync(&second.machine, &[from_first]).await.is_empty(), "held");

        let identity = second.machine.get_identity(alice_ids().0, None).await.unwrap().unwrap();
        identity.own().unwrap().verify().await.unwrap();
        claim(&second, &first, (false, false), 0).await;
        assert!(sends(&second, &first).await);
        let from_first = send(&first, &second, "org.example.pong", json!({})).await;
        let got = sync(&second.machine, &[from_first]).await;
        assert_eq!(got, ["org.example.ping", "org.example.pong"], "the held one first");
    }

    /// An own device our identity does not sign: no claim, no room key
    /// (withheld as unverified), and no secret for its request.
    #[async_test]
    async fn test_an_own_device_our_identity_does_not_sign_gets_nothing() {
        let first = Dev::new(alice_ids()).await;
        let stray = Dev::new((alice_ids().0, device_id!("STRAY"))).await;
        let keys = json!({ "device_keys": { alice_ids().0: {
            alice_ids().1.as_str(): first.answer["device_keys"][alice_ids().0.as_str()][alice_ids().1.as_str()],
            "STRAY": stray.upload["device_keys"],
        } } });
        learn(&first.machine, &merge(&[&first.answer, &keys])).await;
        let device = first.machine.get_device(alice_ids().0, stray.ids.1, None).await.unwrap();
        assert!(!device.unwrap().is_cross_signed_by_owner());
        let missing = first.machine.get_missing_sessions([alice_ids().0].into_iter()).await;
        assert!(missing.unwrap().is_none(), "no claim");
        let shared = share_with(&first, &[alice_ids().0]).await;
        assert!(shared.keys.is_empty());
        assert_eq!(shared.withheld[stray.ids.1]["code"], "m.unverified");

        let request = json!({
            "sender": alice_ids().0,
            "type": "m.secret.request",
            "content": {
                "action": "request",
                "name": SecretName::CrossSigningSelfSigningKey,
                "requesting_device_id": stray.ids.1,
                "request_id": "stray",
            }
        });
        sync(&first.machine, &[request]).await;
        let requests = first.machine.outgoing_requests().await.unwrap();
        let to_stray = requests.iter().any(|r| match r.request() {
            matrix_sdk_crypto::types::requests::AnyOutgoingRequest::ToDeviceRequest(t) => t
                .messages
                .get(alice_ids().0)
                .is_some_and(|m| m.keys().any(|d| d.to_string() == "STRAY")),
            matrix_sdk_crypto::types::requests::AnyOutgoingRequest::KeysClaim(_) => true,
            _ => false,
        });
        assert!(!to_stray, "no secret, and no claim to send one");
    }

    /// P1: Bob's identity changes and, before Alice acknowledges it, Bob (who
    /// sees nothing wrong) sends her a room key and a message. The key is
    /// held, not lost: taken once she acknowledges, so the message and Bob's
    /// later ones on that session are readable.
    #[async_test]
    async fn test_a_room_key_sent_during_an_unacknowledged_change_is_taken_once_acknowledged() {
        let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
        claim(&bob, &alice, (false, false), 0).await;
        learn(&alice.machine, &cross_sign(&bob.machine).await).await;
        let shared = share_with(&bob, &[alice.ids.0]).await;
        let key = shared.keys[alice.ids.1].clone();
        assert!(sync(&alice.machine, &[key]).await.is_empty(), "held");
        let m1 = room_message(&bob, "m1").await;
        assert!(!reads(&alice.machine, &m1, "m1").await);
        assert!(sync(&alice.machine, &[]).await.is_empty(), "while unacknowledged");

        let identity = alice.machine.get_identity(bob.ids.0, None).await.unwrap().unwrap();
        identity.other().unwrap().pin_current_master_key().await.unwrap();
        assert_eq!(sync(&alice.machine, &[]).await, ["m.room_key"]);
        assert!(reads(&alice.machine, &m1, "m1").await);
        assert!(reads(&alice.machine, &room_message(&bob, "m2").await, "m2").await);
    }

    /// P7: Bob's new device is signed by his identity, but Alice still holds
    /// it unsigned when its room key arrives. Held, her store asked for
    /// Bob's devices, and taken once the signature is known.
    #[async_test]
    async fn test_a_new_devices_room_key_waits_for_its_signature() {
        let alice = Dev::new(alice_ids()).await;
        let bob = Dev::new(bob_ids()).await;
        introduce(&alice, &bob).await;
        let bob2 = second_device_unsigned_for(&alice, &bob).await;
        claim(&bob2, &alice, (false, false), 0).await;
        let shared = share_with(&bob2, &[alice.ids.0]).await;
        let key = shared.keys[alice.ids.1].clone();
        assert!(sync(&alice.machine, &[key]).await.is_empty(), "held");
        let queries = alice.machine.outgoing_requests().await.unwrap();
        let asked = queries.iter().any(|r| match r.request() {
            matrix_sdk_crypto::types::requests::AnyOutgoingRequest::KeysQuery(q) => {
                q.device_keys.contains_key(bob.ids.0)
            }
            _ => false,
        });
        assert!(asked, "Bob's devices are asked for");

        learn(&alice.machine, &bob2.answer).await;
        assert_eq!(sync(&alice.machine, &[]).await, ["m.room_key"]);
        assert!(reads(&alice.machine, &room_message(&bob2, "hi").await, "hi").await);
        assert!(reads(&alice.machine, &room_message(&bob2, "later").await, "later").await);
    }

    /// The sending side: a device withheld from for want of trust gets the
    /// room key once it is trusted, from where the session stands (upstream's
    /// sharing), so the room is readable from then on.
    #[async_test]
    async fn test_a_device_trusted_later_gets_the_room_key_from_where_it_stands() {
        let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
        let bob2 = second_device_unsigned_for(&alice, &bob).await;
        let shared = share_with(&alice, &[bob.ids.0]).await;
        assert_eq!(shared.keys.keys().collect::<Vec<_>>(), [bob.ids.1]);
        assert_eq!(shared.withheld[bob2.ids.1]["code"], "m.unverified");
        sync(&bob.machine, &[shared.keys[bob.ids.1].clone()]).await;
        let before = room_message(&alice, "before").await;

        learn(&alice.machine, &bob2.answer).await;
        claim(&alice, &bob2, (false, false), 0).await;
        let shared = share_with(&alice, &[bob.ids.0]).await;
        assert_eq!(shared.keys.keys().collect::<Vec<_>>(), [bob2.ids.1]);
        let key = shared.keys[bob2.ids.1].clone();
        assert_eq!(sync(&bob2.machine, &[key]).await, ["m.room_key"]);
        let after = room_message(&alice, "after").await;
        assert_eq!(session_of(&after), session_of(&before), "no rotation needed");
        assert!(reads(&bob2.machine, &after, "after").await);
        assert!(!reads(&bob2.machine, &before, "before").await);
        assert!(reads(&bob.machine, &after, "after").await);
    }

    /// A claim answered after its device stopped being trusted makes no
    /// session: the check at session creation, behind the claim's own.
    #[async_test]
    async fn test_a_claim_answered_after_trust_is_lost_makes_no_session() {
        let store = Arc::new(MemoryStore::new());
        let alice = Dev::on(alice_ids(), store.clone()).await;
        let bob = Dev::new(bob_ids()).await;
        introduce(&alice, &bob).await;
        let missing = || alice.machine.get_missing_sessions([bob.ids.0].into_iter());
        answer(&alice, &bob, missing().await.unwrap().unwrap(), (false, false), 0).await;
        let second_claim = missing().await.unwrap().unwrap();
        // Bob's identity changes before the second claim's answer.
        learn(&alice.machine, &cross_sign(&bob.machine).await).await;
        answer(&alice, &bob, second_claim, (false, false), 0).await;
        assert_eq!(sessions(&*store, &bob).await, 0, "no session");
        assert!(missing().await.unwrap().is_none(), "nor a claim while unacknowledged");

        let identity = alice.machine.get_identity(bob.ids.0, None).await.unwrap().unwrap();
        identity.other().unwrap().pin_current_master_key().await.unwrap();
        claim(&alice, &bob, (false, false), 1).await;
        assert_eq!(sessions(&*store, &bob).await, 1);
    }

    /// The local blacklist is still honoured with sharing forced to the
    /// identity-based strategy: a blacklisted device gets no room key, though
    /// its owner's identity signs it, and the session rotates away from it.
    #[async_test]
    async fn test_a_blacklisted_device_gets_no_room_key() {
        let (alice, bob) = pair(MemoryStore::new(), (false, false), 0).await;
        let shared = share_with(&alice, &[bob.ids.0]).await;
        sync(&bob.machine, &[shared.keys[bob.ids.1].clone()]).await;
        let before = room_message(&alice, "before").await;
        assert!(reads(&bob.machine, &before, "before").await);

        let device = alice.machine.get_device(bob.ids.0, bob.ids.1, None).await.unwrap().unwrap();
        device.set_local_trust(LocalTrust::BlackListed).await.unwrap();
        let shared = share_with(&alice, &[bob.ids.0]).await;
        assert!(shared.keys.is_empty());
        assert_eq!(shared.withheld[bob.ids.1]["code"], "m.blacklisted");
        let after = room_message(&alice, "after").await;
        assert_ne!(session_of(&after), session_of(&before), "rotated");
        assert!(!reads(&bob.machine, &after, "after").await);
    }
}
