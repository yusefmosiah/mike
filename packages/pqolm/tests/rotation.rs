//! Section 11's timing and supply, as pure functions of the caller's clock:
//! replacing the reusable pair after use or after 7 days, the 14-day grace,
//! retiring at once after a restore, and the 50/25 supply.
mod common;

use common::*;
use pqolm::*;

const DAY: u64 = 24 * 60 * 60;

#[test]
fn a_fresh_pair_is_due_after_7_days_and_not_a_second_before() {
    let mut bob = Dev::new("@b:y", "B");
    assert_eq!(bob.store.rotation_due(NOW), Some(RotationReason::Missing));
    assert_eq!(bob.store.next_deadline(), None);
    bob.store.rotate_reusable_keys(&mut bob.acct, NOW).unwrap();
    assert_eq!(bob.store.rotation_due(NOW), None);
    assert_eq!(bob.store.rotation_due(NOW + 7 * DAY - 1), None);
    assert_eq!(
        bob.store.rotation_due(NOW + 7 * DAY),
        Some(RotationReason::Expired)
    );
    assert_eq!(bob.store.next_deadline(), Some(NOW + REUSABLE_MAX_AGE_SECS));
    // A clock that went backwards is not taken as 7 days.
    assert_eq!(bob.store.rotation_due(NOW - 30 * DAY), None);
}

#[test]
fn a_used_pair_is_due_at_once() {
    for (lr, fb) in [(true, false), (false, true), (true, true)] {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        assert_eq!(bob.store.rotation_due(NOW), None);
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
        assert_eq!(
            bob.store.rotation_due(NOW),
            Some(RotationReason::Used),
            "LR={lr} FB={fb}"
        );
    }
    // A one-time exchange uses neither.
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    bob.reusable();
    let (o, m, id) = start(&alice, &mut bob, false, false);
    accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
    assert_eq!(bob.store.rotation_due(NOW), None);
    // The home reporting the fallback key claimed counts as use.
    bob.store.mark_reusable_keys_used().unwrap();
    assert_eq!(bob.store.rotation_due(NOW), Some(RotationReason::Used));
}

#[test]
fn rotation_keeps_the_previous_pair_for_14_days_then_erases_both_halves() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, true, true);
    let old_fallback = m.one_time_key();
    let new = bob
        .store
        .rotate_reusable_keys(&mut bob.acct, NOW + DAY)
        .unwrap();
    assert_ne!(new.kem_key_id, id);
    assert_eq!(new.kem_public.len(), KEM_PUBLIC_LEN);
    assert!(
        new.erased_kem_prekeys.is_empty(),
        "the previous pair is kept"
    );
    assert_eq!(
        fallback_keys(&bob.acct).unwrap(),
        FallbackKeys {
            current: Some(new.fallback_key),
            previous: Some(old_fallback)
        }
    );
    assert_eq!(
        bob.store.last_resort_ids(),
        vec![id.clone(), new.kem_key_id.clone()]
    );
    assert_eq!(
        bob.store.current_last_resort_id(),
        Some(new.kem_key_id.as_str())
    );
    assert_eq!(bob.store.next_deadline(), Some(NOW + DAY + 7 * DAY));

    // Grace: the in-flight exchange under the previous pair is accepted.
    let in_flight = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    drop(in_flight);
    assert_eq!(
        bob.store
            .erase_expired_reusable_keys(&mut bob.acct, NOW + DAY + 14 * DAY - 1)
            .unwrap(),
        None
    );
    assert_eq!(bob.store.last_resort_ids().len(), 2);
    let before = state(&bob);
    assert_eq!(
        bob.store
            .erase_expired_reusable_keys(&mut bob.acct, NOW + DAY + 14 * DAY)
            .unwrap(),
        Some(id.clone()),
        "the erased prekey is named, for a caller keeping its replay rows apart"
    );
    assert_ne!(state(&bob), before);
    assert_eq!(bob.store.last_resort_ids(), vec![new.kem_key_id.clone()]);
    assert_eq!(
        fallback_keys(&bob.acct).unwrap(),
        FallbackKeys {
            current: Some(new.fallback_key),
            previous: None
        },
        "the fallback key went with its prekey"
    );
    assert!(bob.acct.find_one_time_key(&old_fallback).is_none());
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownKemPrekey
    );
    // Nothing more to erase.
    assert_eq!(
        bob.store
            .erase_expired_reusable_keys(&mut bob.acct, NOW + 100 * DAY)
            .unwrap(),
        None
    );
    bob.store.check_consistency(&bob.acct).unwrap();
}

#[test]
fn a_second_rotation_within_the_grace_period_erases_the_oldest_pair_at_once() {
    // At most two of each (section 11) and vodozemac's two fallback slots win
    // over the 14-day grace: the oldest pair goes at once, and a first
    // message still in flight to it is refused. See README "Rotation".
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, true, true);
    bob.store
        .rotate_reusable_keys(&mut bob.acct, NOW + DAY)
        .unwrap();
    let second = bob
        .store
        .rotate_reusable_keys(&mut bob.acct, NOW + 2 * DAY)
        .unwrap();
    assert_eq!(second.erased_kem_prekeys, vec![id.clone()]);
    assert_eq!(bob.store.last_resort_ids().len(), 2);
    assert!(!bob.store.last_resort_ids().contains(&id));
    assert!(!is_fallback_key(&bob.acct, &m.one_time_key()).unwrap());
    assert_eq!(
        accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap_err(),
        Error::UnknownKemPrekey
    );
    bob.store.check_consistency(&bob.acct).unwrap();
}

#[test]
fn after_a_restore_both_pairs_are_retired_at_once() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o1, m1, id1) = start(&alice, &mut bob, true, true);
    bob.store
        .rotate_reusable_keys(&mut bob.acct, NOW + DAY)
        .unwrap();
    bob.acct.mark_keys_as_published();
    bob.store.mark_published().unwrap();
    let (o2, m2, id2) = start(&alice, &mut bob, true, true);
    let (otk_before, one_time_prekeys) = (bob.acct.stored_one_time_key_count(), {
        bob.store.generate_one_time_prekey(NOW).unwrap();
        bob.store.len() - 2
    });

    let held = bob.store.last_resort_ids();
    let new = bob
        .store
        .retire_after_restore(&mut bob.acct, NOW + 2 * DAY)
        .unwrap();
    assert_eq!(new.erased_kem_prekeys, held);
    assert_eq!(bob.store.last_resort_ids(), vec![new.kem_key_id.clone()]);
    assert_eq!(
        fallback_keys(&bob.acct).unwrap(),
        FallbackKeys {
            current: Some(new.fallback_key),
            previous: None
        }
    );
    assert_eq!(
        bob.store.len(),
        one_time_prekeys + 1,
        "one-time prekeys stay"
    );
    assert_eq!(bob.acct.stored_one_time_key_count(), otk_before);
    assert_eq!(bob.store.rotation_due(NOW + 2 * DAY), None);
    assert_eq!(
        bob.store.unpublished_ids().len(),
        2,
        "the new pair is unpublished"
    );
    for (o, m, id) in [(&o1, &m1, &id1), (&o2, &m2, &id2)] {
        assert_eq!(
            accept(&alice, &mut bob, m, id, &o.kem_ciphertext).unwrap_err(),
            Error::UnknownKemPrekey
        );
    }
    bob.store.check_consistency(&bob.acct).unwrap();
}

#[test]
fn rotation_refuses_without_change_when_the_account_moved_behind_the_store() {
    let mut bob = Dev::new("@b:y", "B");
    bob.reusable();
    bob.acct.forget_fallback_key(); // nothing to forget yet: still consistent
    bob.store.check_consistency(&bob.acct).unwrap();
    bob.store.rotate_reusable_keys(&mut bob.acct, NOW).unwrap();
    bob.acct.forget_fallback_key(); // the previous one, behind the store's back
    let before = state(&bob);
    assert!(!bob.store.needs_retirement(), "not noticed yet");
    assert_eq!(
        bob.store
            .erase_expired_reusable_keys(&mut bob.acct, NOW + 100 * DAY)
            .unwrap_err(),
        Error::NeedsRetirement
    );
    assert!(bob.store.needs_retirement(), "noticed by the refusal");
    assert_eq!(
        bob.store
            .rotate_reusable_keys(&mut bob.acct, NOW)
            .unwrap_err(),
        Error::NeedsRetirement
    );
    assert_eq!(state(&bob), before, "the stored state did not change");
    assert_eq!(
        bob.store.rotation_due(NOW + 100 * DAY),
        Some(RotationReason::NeedsRetirement)
    );
    bob.store.retire_after_restore(&mut bob.acct, NOW).unwrap();
    assert!(!bob.store.needs_retirement());
    bob.store.check_consistency(&bob.acct).unwrap();
}

#[test]
fn supply_tops_up_to_50_when_the_home_reports_fewer_than_25() {
    for (reported, unpublished, want) in [
        (0, 0, 50),
        (24, 0, 26),
        (25, 0, 0),
        (50, 0, 0),
        (1000, 0, 0),
        (10, 30, 10),
        (0, 50, 0),
        (0, 70, 0),
    ] {
        assert_eq!(
            supply_shortfall(reported, unpublished),
            want,
            "{reported} on the home, {unpublished} unpublished"
        );
    }
    let mut bob = Dev::new("@b:y", "B");
    bob.reusable(); // reusable keys are not counted
    assert_eq!(bob.store.one_time_prekeys_to_generate(0), 50);
    for _ in 0..20 {
        bob.store.generate_one_time_prekey(NOW).unwrap();
    }
    assert_eq!(bob.store.one_time_prekeys_to_generate(0), 30);
    assert_eq!(bob.store.one_time_prekeys_to_generate(24), 6);
    assert_eq!(bob.store.one_time_prekeys_to_generate(25), 0);
    let upload = bob
        .store
        .unpublished_signed_prekeys(&bob.acct, "@b:y", "B")
        .unwrap();
    assert_eq!(upload.as_object().unwrap().len(), 20);
    let dev = bob.verified();
    for (name, obj) in upload.as_object().unwrap() {
        let id = name.strip_prefix("x.mlkem768:").unwrap();
        let kem = KemPrekey::from_signed_json(&obj.to_string(), id, &dev).unwrap();
        assert!(!kem.is_last_resort());
    }
    bob.store.mark_published().unwrap();
    assert!(bob.store.unpublished_ids().is_empty());
    assert_eq!(bob.store.one_time_prekeys_to_generate(20), 30);
}

#[test]
fn only_one_time_prekeys_can_be_removed_one_by_one() {
    let mut bob = Dev::new("@b:y", "B");
    let (lr, _) = bob.reusable();
    let (one, _) = bob.store.generate_one_time_prekey(NOW).unwrap();
    assert!(!bob.store.remove_one_time_prekey(&lr).unwrap());
    assert!(bob.store.remove_one_time_prekey(&one).unwrap());
    assert!(!bob.store.remove_one_time_prekey(&one).unwrap());
    assert_eq!(bob.store.last_resort_ids(), vec![lr]);
    bob.store.check_consistency(&bob.acct).unwrap();
}
