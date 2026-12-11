//! A test device: an Olm account, its prekey store, and the signed objects
//! it would upload.
#![allow(dead_code)]

use pqolm::*;
use serde_json::{json, Value};
use vodozemac::olm::{Account, OlmMessage, PreKeyMessage};

pub const ROOM: &str = ROOM_ALGORITHM;

pub struct Dev {
    pub acct: Account,
    pub user: String,
    pub device: String,
    pub store: PrekeyStore,
}

impl Dev {
    pub fn new(user: &str, device: &str) -> Dev {
        Dev {
            acct: Account::new(),
            user: user.into(),
            device: device.into(),
            store: PrekeyStore::default(),
        }
    }
    /// Same keys, other names.
    pub fn alias(&self, user: &str, device: &str) -> Dev {
        Dev {
            acct: Account::from_pickle(self.acct.pickle()),
            user: user.into(),
            device: device.into(),
            store: PrekeyStore::default(),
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
    pub fn fallback(&mut self) -> String {
        let k = self.store.generate_fallback_key(&mut self.acct).unwrap();
        self.acct.mark_keys_as_published();
        self.sign(json!({ "key": k.to_base64(), "fallback": true }))
            .to_string()
    }
    /// The current Curve25519 fallback key, as the store records it.
    pub fn fallback_current(&self) -> vodozemac::Curve25519PublicKey {
        self.store.fallback_keys()[0]
    }
    pub fn kem_object(&self, id: &str, public: &[u8], last_resort: bool) -> Value {
        let mut o = json!({ "algorithm": KEM_KEY_ALGORITHM, "user_id": self.user, "device_id": self.device, "key_id": id, "key": vodozemac::base64_encode(public) });
        if last_resort {
            o["fallback"] = json!(true);
        }
        o
    }
    /// (key id, signed object, public key)
    pub fn kem(&mut self, last_resort: bool) -> (String, String, Vec<u8>) {
        let (id, public) = self.store.generate(last_resort).unwrap();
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
    let dev = bob.verified();
    let otk =
        CurveOneTimeKey::from_signed_json(&if fallback { bob.fallback() } else { bob.otk() }, &dev)
            .unwrap();
    let (id, obj, _) = bob.kem(last_resort);
    let kem = KemPrekey::from_signed_json(&obj, &id, &dev).unwrap();
    let mut o = create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap();
    let m = first(&mut o, "room key");
    (o, m, id)
}

pub fn accept(
    alice: &Dev,
    bob: &mut Dev,
    m: &PreKeyMessage,
    id: &str,
    ct: &[u8],
) -> Result<Inbound, Error> {
    let a = alice.verified();
    let (user, device) = (bob.user.clone(), bob.device.clone());
    create_inbound(&mut bob.acct, &user, &device, &mut bob.store, &a, m, id, ct)
}

/// What a refusal must leave unchanged on the responder.
#[derive(Debug, PartialEq, Eq)]
pub struct Spendable {
    pub one_time_keys: usize,
    pub kem_prekeys: usize,
    pub replay_entries: usize,
}

pub fn spendable(bob: &Dev, kid: &str) -> Spendable {
    Spendable {
        one_time_keys: bob.acct.stored_one_time_key_count(),
        kem_prekeys: bob.store.len(),
        replay_entries: bob.store.replay_record_len(kid),
    }
}
