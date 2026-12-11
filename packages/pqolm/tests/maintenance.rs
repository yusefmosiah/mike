//! The `maintenance` module's bounds and adoption, end to end through an
//! exchange: a one-time prekey erased at the cap is refused, and an account
//! that lived without a store still accepts an exchange on its old
//! Curve25519 fallback key through the grace period.
mod common;

use common::*;
use pqolm::maintenance::{new_device, on_report, upkeep};
use pqolm::*;
use serde_json::json;

/// A prekey erased because the store reached [`MAX_ONE_TIME_PREKEYS`] fails
/// closed: the exchange naming it is refused and spends nothing.
#[test]
fn a_one_time_prekey_erased_at_the_cap_is_refused() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    bob.reusable();
    // The exchange's one-time prekey is the oldest the store holds.
    let (o, m, id) = start(&alice, &mut bob, false, false);
    for _ in 0..MAX_ONE_TIME_PREKEYS {
        bob.store.generate_one_time_prekey(NOW).unwrap();
    }
    assert_eq!(bob.store.len(), MAX_ONE_TIME_PREKEYS + 1);
    assert!(!bob.store.unpublished_ids().contains(&id));
    let before = spendable(&bob, &id);
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownKemPrekey
    );
    assert_eq!(spendable(&bob, &id), before);
    // The newest prekeys are all still held.
    let (o, m, id) = start(&alice, &mut bob, false, false);
    assert_eq!(bob.store.len(), MAX_ONE_TIME_PREKEYS + 1);
    accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
}

/// A home that always reports zero one-time keys, cycle after cycle: the
/// store holds at most the cap and the reusable pair.
#[test]
fn reports_of_zero_forever_keep_the_store_at_the_cap() {
    let mut bob = Dev::new("@b:y", "B");
    bob.store = new_device(&mut bob.acct, NOW).unwrap();
    for _ in 0..MAX_ONE_TIME_PREKEYS / SUPPLY_TARGET + 5 {
        bob.store.mark_published().unwrap();
        bob.acct.mark_keys_as_published();
        on_report(&mut bob.store, &mut bob.acct, Some(0), None, NOW).unwrap();
    }
    assert_eq!(bob.store.len(), MAX_ONE_TIME_PREKEYS + 1);
    bob.store.check_consistency(&bob.acct).unwrap();
}

/// A classical account (one fallback key, published) gets a store: a peer
/// that claimed the old fallback key before the new pair was uploaded still
/// sets up a session on it, until the grace ends.
#[test]
fn an_adopted_account_accepts_its_old_fallback_key_through_the_grace() {
    let alice = Dev::new("@a:x", "A");
    let mut bob = Dev::new("@b:y", "B");
    bob.acct.generate_fallback_key();
    bob.acct.mark_keys_as_published();
    let old = fallback_keys(&bob.acct).unwrap().current.unwrap();
    // Claimed by the peer before the device adopted the store.
    let signed_old = bob
        .sign(json!({ "key": old.to_base64(), "fallback": true }))
        .to_string();
    bob.store = new_device(&mut bob.acct, NOW).unwrap();
    bob.store.mark_published().unwrap();
    bob.acct.mark_keys_as_published();

    let dev = bob.verified();
    let otk = CurveOneTimeKey::from_signed_json(&signed_old, &dev).unwrap();
    let (kid, obj, _) = bob.kem(false);
    let kem = KemPrekey::from_signed_json(&obj, &kid, &dev).unwrap();
    let mut o = create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap();
    let m = first(&mut o, "room key");
    accept(&alice, &mut bob, &m, &kid, &o.kem_ciphertext).unwrap();

    // A second exchange on the old fallback key after the grace: refused.
    let (kid, obj, _) = bob.kem(false);
    let kem = KemPrekey::from_signed_json(&obj, &kid, &dev).unwrap();
    let mut o = create_outbound(&alice.acct, &alice.user, &alice.device, &dev, &otk, &kem).unwrap();
    let m = first(&mut o, "room key");
    bob.store.mark_published().unwrap();
    upkeep(&mut bob.store, &mut bob.acct, NOW + REUSABLE_GRACE_SECS).unwrap();
    assert!(!is_fallback_key(&bob.acct, &old).unwrap());
    assert_eq!(
        accept(&alice, &mut bob, &m, &kid, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownOneTimeKey
    );
}
