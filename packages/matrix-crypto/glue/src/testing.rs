//! For upstream's own test helpers only (`machine/test_helpers.rs`, with the
//! feature on): a session there needs a key of each kind, and the helpers
//! claim only the Curve25519 one. They set aside each device's ML-KEM
//! prekeys from its upload here, and pair each claimed key with one of them.

use std::{collections::BTreeMap, sync::Mutex};

use pqolm::event::KemFields;
use ruma::{DeviceId, OneTimeKeyAlgorithm, UserId};
use serde::Serialize;
use vodozemac::olm::{Account, PreKeyMessage};

use crate::{Keys, Prekeys, responder::Accepted};

/// The uploaded ML-KEM prekeys, by the device's Curve25519 key.
static UPLOADED: Mutex<BTreeMap<String, Keys>> = Mutex::new(BTreeMap::new());

/// Sets aside the ML-KEM prekeys of `keys`, uploaded by the device with
/// Curve25519 key `curve`.
pub fn set_aside(curve: String, keys: &Keys) {
    let kem = OneTimeKeyAlgorithm::from(pqolm::KEM_KEY_ALGORITHM);
    let kem = keys.iter().filter(|(id, _)| id.algorithm() == kem);
    let kem = kem.map(|(i, k)| (i.clone(), k.clone())).collect();
    UPLOADED.lock().unwrap().insert(curve, kem);
}

/// `keys`, claimed from the device with Curve25519 key `curve`, with one of
/// its set-aside prekeys: a one-time prekey is handed out once, the
/// last-resort one (the only one set aside from a fallback upload) every
/// time.
pub fn with_prekey(curve: &str, keys: &Keys) -> Keys {
    let mut uploaded = UPLOADED.lock().unwrap();
    let kem = uploaded.get_mut(curve).expect("Set aside by the helpers");
    let prekey = match kem.len() {
        0 | 1 => kem.first_key_value().map(|(i, k)| (i.clone(), k.clone())),
        _ => kem.pop_last(),
    };
    keys.clone().into_iter().chain(prekey).collect()
}

/// For upstream's `Account::create_session_for_test_helper`: the first of
/// `keys` with the last-resort prekey of `prekeys` (of `account`, device
/// `own`), as a claim of both kinds from that device returns them.
pub fn with_last_resort(
    prekeys: &Prekeys,
    account: &Account,
    (user, device): (&UserId, &DeviceId),
    keys: Keys,
) -> Keys {
    let store = prekeys.store();
    let id = store
        .current_last_resort_id()
        .expect("A last-resort prekey");
    let kem = store.signed_prekey(account, user.as_str(), device.as_str(), id);
    let kem: Keys = serde_json::from_value(kem.expect("Signed")).expect("A key object");
    keys.into_iter().take(1).chain(kem).collect()
}

/// For the same helper: `prekeys` (of `account`, device `own`) accept a
/// pre-key message from the initiator's device (user, device id and signed
/// keys), as a sync would.
pub fn accept(
    prekeys: &mut Prekeys,
    account: &Account,
    own: (&UserId, &DeviceId),
    (user, device, keys): (&UserId, &DeviceId, &impl Serialize),
    message: &PreKeyMessage,
    kem: &KemFields,
) -> Accepted {
    let initiator = crate::responder::initiator_device(user, [(device, keys)]);
    let initiator = initiator.expect("Signed keys").expect("One device");
    prekeys
        .accept(account, own, &initiator, message, kem)
        .expect("Accepted")
}
