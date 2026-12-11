use pqolm::{CurveOneTimeKey, Error, KemPrekey, Outbound, VerifiedDevice};
use ruma::{DeviceId, UserId};
use serde::Serialize;
use vodozemac::olm::Account;

use crate::Keys;

/// Creates a hybrid Olm session (section 6 of the session set-up's
/// specification) for our device `own` (user and device ids) with the device
/// `peer` (user and device ids, and its signed device keys: the device store's
/// object, never one from a claim), from what its two key claims returned:
/// `key_map` must hold exactly one `signed_curve25519` key and one
/// `x.mlkem768` prekey. Every check is `pqolm`'s; a refusal makes nothing.
pub fn create_outbound(
    account: &Account,
    (own_user, own_device): (&UserId, &DeviceId),
    (peer_user, peer_device, peer_keys): (&UserId, &DeviceId, &impl Serialize),
    key_map: &Keys,
) -> Result<Outbound, Error> {
    let one = |algorithm: &str| {
        let mut keys = key_map
            .iter()
            .filter(|(id, _)| id.algorithm().as_str() == algorithm);
        match (keys.next(), keys.next()) {
            (Some((id, key)), None) => Ok((id.key_name().as_str(), key.json().get())),
            _ => Err(Error::Malformed("claimed keys")),
        }
    };
    let ((_, curve), (key_id, kem)) = (
        one(pqolm::SIGNED_CURVE25519)?,
        one(pqolm::KEM_KEY_ALGORITHM)?,
    );
    let json = serde_json::to_string(peer_keys).map_err(|_| Error::Malformed("device keys"))?;
    let peer = VerifiedDevice::from_signed_json(&json, peer_user.as_str(), peer_device.as_str())?;
    let one_time_key = CurveOneTimeKey::from_signed_json(curve, &peer)?;
    let kem = KemPrekey::from_signed_json(kem, key_id, &peer)?;
    pqolm::create_outbound(
        account,
        own_user.as_str(),
        own_device.as_str(),
        &peer,
        &one_time_key,
        &kem,
    )
}
