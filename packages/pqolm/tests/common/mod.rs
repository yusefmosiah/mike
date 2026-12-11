//! A test device: an Olm account, its prekey store, and the signed objects
//! it would upload.
#![allow(dead_code)]

use pqolm::kem::Kem;
use pqolm::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use vodozemac::olm::{Account, OlmMessage, PreKeyMessage};

pub const ROOM: &str = ROOM_ALGORITHM;
/// The tests' clock: seconds since the Unix epoch.
pub const NOW: u64 = 1_765_411_200;

pub struct Dev {
    pub acct: Account,
    pub user: String,
    pub device: String,
    pub store: PrekeyStore,
}

impl Dev {
    pub fn new(user: &str, device: &str) -> Dev {
        let acct = Account::new();
        let store = PrekeyStore::new(&acct);
        Dev {
            acct,
            user: user.into(),
            device: device.into(),
            store,
        }
    }
    /// Same keys, other names.
    pub fn alias(&self, user: &str, device: &str) -> Dev {
        let acct = Account::from_pickle(self.acct.pickle());
        let store = PrekeyStore::new(&acct);
        Dev {
            acct,
            user: user.into(),
            device: device.into(),
            store,
        }
    }
    pub fn sign(&self, o: Value) -> Value {
        sign_object(&self.acct, &self.user, &self.device, o).unwrap()
    }
    pub fn device_object_as(&self, user: &str, device: &str, algorithms: &[&str]) -> Value {
        self.sign(json!({ "user_id": user, "device_id": device, "algorithms": algorithms,
            "keys": { format!("curve25519:{device}"): self.acct.curve25519_key().to_base64(), format!("ed25519:{device}"): self.acct.ed25519_key().to_base64() } }))
    }
    pub fn device_object(&self) -> Value {
        self.device_object_as(&self.user, &self.device, &[ALGORITHM, ROOM])
    }
    pub fn device_keys(&self) -> String {
        self.device_object().to_string()
    }
    pub fn verified(&self) -> VerifiedDevice {
        VerifiedDevice::from_signed_json(&self.device_keys(), &self.user, &self.device).unwrap()
    }
    pub fn otk(&mut self) -> String {
        let k = self.acct.generate_one_time_keys(1).created[0];
        self.acct.mark_keys_as_published();
        self.sign(json!({ "key": k.to_base64() })).to_string()
    }
    /// Makes the reusable pair if none is held; returns the current one.
    pub fn reusable(&mut self) -> (String, vodozemac::Curve25519PublicKey) {
        if self.store.current_last_resort_id().is_none() {
            self.store
                .rotate_reusable_keys(&mut self.acct, NOW)
                .unwrap();
            self.acct.mark_keys_as_published();
            self.store.mark_published().unwrap();
        }
        (
            self.store.current_last_resort_id().unwrap().to_owned(),
            self.fallback_current(),
        )
    }
    /// The signed current Curve25519 fallback key (made with its pair if
    /// none is held).
    pub fn fallback(&mut self) -> String {
        let (_, k) = self.reusable();
        self.sign(json!({ "key": k.to_base64(), "fallback": true }))
            .to_string()
    }
    /// The current Curve25519 fallback key, read from the account.
    pub fn fallback_current(&self) -> vodozemac::Curve25519PublicKey {
        fallback_keys(&self.acct).unwrap().current.unwrap()
    }
    /// The encapsulation key of a held prekey, from its signed object.
    pub fn kem_public(&self, id: &str) -> Vec<u8> {
        let signed = self
            .store
            .signed_prekey(&self.acct, &self.user, &self.device, id)
            .unwrap();
        vodozemac::base64_decode(
            signed[format!("{KEM_KEY_ALGORITHM}:{id}")]["key"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    }
    pub fn kem_object(&self, id: &str, public: &[u8], last_resort: bool) -> Value {
        let mut o = json!({ "algorithm": KEM_KEY_ALGORITHM, "user_id": self.user, "device_id": self.device, "key_id": id, "key": vodozemac::base64_encode(public) });
        if last_resort {
            o["fallback"] = json!(true);
        }
        o
    }
    /// (key id, signed object, public key): a new one-time prekey, or the
    /// current last-resort prekey (made with its pair if none is held).
    pub fn kem(&mut self, last_resort: bool) -> (String, String, Vec<u8>) {
        let id = if last_resort {
            self.reusable().0
        } else {
            self.store.generate_one_time_prekey(NOW).unwrap().0
        };
        let public = self.kem_public(&id);
        let signed = self
            .store
            .signed_prekey(&self.acct, &self.user, &self.device, &id)
            .unwrap();
        let o = signed[format!("{KEM_KEY_ALGORITHM}:{id}")].to_string();
        (id, o, public)
    }
}

pub fn first(o: &mut Outbound, text: &str) -> PreKeyMessage {
    let OlmMessage::PreKey(m) = o.session.encrypt(text).unwrap() else {
        panic!("not a pre-key message")
    };
    m
}

/// alice claims bob's keys and makes the first message. `fallback` picks
/// bob's Curve25519 fallback key; `last_resort` his last-resort prekey.
pub fn start(
    alice: &Dev,
    bob: &mut Dev,
    last_resort: bool,
    fallback: bool,
) -> (Outbound, PreKeyMessage, String) {
    start_with(alice, bob, last_resort, fallback, "room key")
}

/// [`start`] with a chosen first message.
pub fn start_with(
    alice: &Dev,
    bob: &mut Dev,
    last_resort: bool,
    fallback: bool,
    text: &str,
) -> (Outbound, PreKeyMessage, String) {
    let dev = bob.verified();
    let otk =
        CurveOneTimeKey::from_signed_json(&if fallback { bob.fallback() } else { bob.otk() }, &dev)
            .unwrap();
    let (id, obj, _) = bob.kem(last_resort);
    let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
    let mut o = create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap();
    let m = first(&mut o, text);
    (o, m, id)
}

/// The responder's phases at once: create, prepare, then (the caller's
/// transaction having "succeeded") commit.
#[allow(clippy::too_many_arguments)]
pub fn accept_as<K: Kem>(
    acct: &mut Account,
    user: &str,
    device: &str,
    store: &mut PrekeyStore<K>,
    initiator: &VerifiedDevice,
    m: &PreKeyMessage,
    id: &str,
    ct: &[u8],
) -> Result<Inbound, Error> {
    let prepared = create_inbound(acct, user, device, store, initiator, m, id, ct)?
        .prepare(acct, store)
        .map_err(|(e, _)| e)?;
    assert!(prepared.is_current(acct, store));
    prepared.commit(acct, store).map_err(|(e, _)| e)
}

pub fn pending(
    alice: &Dev,
    bob: &Dev,
    m: &PreKeyMessage,
    id: &str,
    ct: &[u8],
) -> Result<PendingInbound, Error> {
    create_inbound(
        &bob.acct,
        &bob.user,
        &bob.device,
        &bob.store,
        &alice.verified(),
        m,
        id,
        ct,
    )
}

pub fn accept(
    alice: &Dev,
    bob: &mut Dev,
    m: &PreKeyMessage,
    id: &str,
    ct: &[u8],
) -> Result<Inbound, Error> {
    let prepared = prepared(alice, bob, m, id, ct)?;
    prepared
        .commit(&mut bob.acct, &mut bob.store)
        .map_err(|(e, _)| e)
}

/// `pending`, then prepared against bob's current state.
pub fn prepared(
    alice: &Dev,
    bob: &Dev,
    m: &PreKeyMessage,
    id: &str,
    ct: &[u8],
) -> Result<PreparedInbound, Error> {
    pending(alice, bob, m, id, ct)?
        .prepare(&bob.acct, &bob.store)
        .map_err(|(e, _)| e)
}

/// SHA-256 of the responder's whole persisted state (account and prekey
/// store pickles).
pub fn state(bob: &Dev) -> String {
    let json = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    Sha256::digest(json.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a refusal must leave unchanged on the responder: the counts, and the
/// whole persisted state.
#[derive(Debug, PartialEq, Eq)]
pub struct Spendable {
    pub one_time_keys: usize,
    pub kem_prekeys: usize,
    pub replay_entries: usize,
    pub state: String,
}

pub fn spendable(bob: &Dev, kid: &str) -> Spendable {
    Spendable {
        one_time_keys: bob.acct.stored_one_time_key_count(),
        kem_prekeys: bob.store.len(),
        replay_entries: bob.store.replay_record_len(kid),
        state: state(bob),
    }
}
