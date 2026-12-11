//! What a client library does with its prekey store around key upload and
//! sync (sections 5 and 11), so that its own code only reads the clock,
//! passes on what the home reported, and puts the objects into its upload:
//!
//! - [`new_device`]: a new device's store, with the supply of one-time
//!   prekeys and the first reusable pair already made, so that the device's
//!   first upload carries both kinds;
//! - [`on_report`]: what the home reports after an upload or in a sync (the
//!   `x.mlkem768` one-time count and the unused fallback kinds): tops up the
//!   supply, marks the reusable pair used, and runs [`upkeep`];
//! - [`upkeep`]: the timers of section 11, driven by the caller's `now`;
//! - [`upload_objects`]: the signed objects to upload, split the way the key
//!   upload carries them.
//!
//! **Nothing is made while an upload may be in flight.** A successful
//! upload's response marks every prekey held as published
//! ([`PrekeyStore::mark_published`]), as vodozemac marks every key of the
//! account. So new one-time prekeys are made only when none is waiting to
//! be uploaded, and the reusable pair is replaced only when neither of the
//! current pair's keys is: a key made after a request was built would
//! otherwise be marked published without having been sent. This mirrors the
//! Matrix client libraries' own rule for Curve25519 one-time and fallback
//! keys. Until the waiting keys are uploaded, a due rotation waits.

use serde_json::{Map, Value};
use vodozemac::olm::Account;

use crate::kem::Kem;
use crate::{Error, PrekeyStore, RotationReason, KEM_KEY_ALGORITHM, SIGNED_CURVE25519};

/// The signed prekey objects ([`PrekeyStore::unpublished_signed_prekeys`],
/// unchanged), each under its name `x.mlkem768:<id>`, split as the key
/// upload carries them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadObjects {
    /// The one-time prekeys: for the upload's `one_time_keys`.
    pub one_time_keys: Map<String, Value>,
    /// The last-resort prekeys: for the upload's `fallback_keys`.
    pub fallback_keys: Map<String, Value>,
}

/// What [`on_report`] and [`upkeep`] did, for the caller's log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Upkeep {
    /// One-time prekeys made.
    pub generated: usize,
    /// The current pair was marked used by this report.
    pub marked_used: bool,
    /// The pair was replaced, and why.
    pub rotated: Option<RotationReason>,
    /// The id of the previous last-resort prekey erased after its grace.
    pub erased: Option<String>,
    /// A rotation is due but waits for the keys not yet uploaded.
    pub waiting_for_upload: Option<RotationReason>,
}

/// A new device's prekey store: [`crate::SUPPLY_TARGET`] one-time prekeys and
/// the first reusable pair (a last-resort prekey and, on `account`, a
/// Curve25519 fallback key), all unpublished. `account` must be new: one
/// that already holds a fallback key belongs with
/// [`PrekeyStore::for_existing_account`].
pub fn new_device<K: Kem>(account: &mut Account, now: u64) -> Result<PrekeyStore<K>, Error> {
    let mut store = PrekeyStore::new(account);
    for _ in 0..crate::SUPPLY_TARGET {
        store.generate_one_time_prekey(now)?;
    }
    store.rotate_reusable_keys(account, now)?;
    Ok(store)
}

/// What the home reported, after an upload or in a sync.
///
/// - `one_time_count`: the home's count of `x.mlkem768` one-time keys, or
///   `None` if this report says nothing about it. A count the home omits
///   where omission means zero (the key upload response; classic sync) is
///   passed as `Some(0)`.
/// - `unused_fallback_kinds`: the key kinds whose fallback key the home
///   still holds unused, or `None` if the report does not say. When the
///   current pair has been published and either kind (`x.mlkem768` or
///   `signed_curve25519`) is missing from the list, the home has handed it
///   out: the pair is marked used, and replaced (section 11).
///
/// Then tops up the one-time supply (section 11's 50/25 rule, only when none
/// is waiting for upload) and runs [`upkeep`]. On an error, what was done
/// before it stays done (all in memory; nothing is lost by retrying).
pub fn on_report<K: Kem>(
    store: &mut PrekeyStore<K>,
    account: &mut Account,
    one_time_count: Option<u64>,
    unused_fallback_kinds: Option<&[&str]>,
    now: u64,
) -> Result<Upkeep, Error> {
    let mut generated = 0;
    if let Some(reported) = one_time_count {
        if !one_time_waiting(store) {
            generated = store.one_time_prekeys_to_generate(reported);
            for _ in 0..generated {
                store.generate_one_time_prekey(now)?;
            }
        }
    }
    let mut marked_used = false;
    if let Some(unused) = unused_fallback_kinds {
        let handed_out = [KEM_KEY_ALGORITHM, SIGNED_CURVE25519]
            .iter()
            .any(|kind| !unused.contains(kind));
        if handed_out && pair_published(store, account) && !store.needs_retirement() {
            let before = store.rotation_due(now);
            store.mark_reusable_keys_used()?;
            marked_used = before != store.rotation_due(now);
        }
    }
    let done = upkeep(store, account, now)?;
    Ok(Upkeep {
        generated,
        marked_used,
        ..done
    })
}

/// Section 11's timers at `now`: erases the previous pair once its 14 days
/// of grace are over, and replaces the current pair when
/// [`PrekeyStore::rotation_due`] says so (missing, used, its replay record
/// full, or 7 days old), unless a key of the current pair is still waiting
/// for upload (see the module documentation).
///
/// In the [`PrekeyStore::needs_retirement`] state nothing is rotated or
/// erased and this is [`Error::NeedsRetirement`]: only
/// [`PrekeyStore::retire_after_restore`] runs then, and whether to call it is
/// the caller's (after a restore, or when one cannot be ruled out).
pub fn upkeep<K: Kem>(
    store: &mut PrekeyStore<K>,
    account: &mut Account,
    now: u64,
) -> Result<Upkeep, Error> {
    if store.needs_retirement() {
        return Err(Error::NeedsRetirement);
    }
    let mut done = Upkeep {
        erased: store.erase_expired_reusable_keys(account, now)?,
        ..Upkeep::default()
    };
    if let Some(reason) = store.rotation_due(now) {
        if reusable_waiting(store, account) {
            done.waiting_for_upload = Some(reason);
        } else {
            store.rotate_reusable_keys(account, now)?;
            done.rotated = Some(reason);
        }
    }
    Ok(done)
}

/// The signed objects of every prekey not yet published, for the key upload.
pub fn upload_objects<K: Kem>(
    store: &PrekeyStore<K>,
    account: &Account,
    user_id: &str,
    device_id: &str,
) -> Result<UploadObjects, Error> {
    let Value::Object(objects) = store.unpublished_signed_prekeys(account, user_id, device_id)?
    else {
        return Err(Error::Malformed("signed prekeys"));
    };
    let last_resort = store.last_resort_ids();
    let mut out = UploadObjects::default();
    for (name, object) in objects {
        let id = name
            .strip_prefix(KEM_KEY_ALGORITHM)
            .and_then(|n| n.strip_prefix(':'));
        if id.is_some_and(|id| last_resort.iter().any(|lr| lr == id)) {
            out.fallback_keys.insert(name, object);
        } else {
            out.one_time_keys.insert(name, object);
        }
    }
    Ok(out)
}

/// A one-time prekey is made and not yet published.
fn one_time_waiting<K: Kem>(store: &PrekeyStore<K>) -> bool {
    let last_resort = store.last_resort_ids();
    store
        .unpublished_ids()
        .iter()
        .any(|id| !last_resort.contains(id))
}

/// A key of the current reusable pair is made and not yet published: the
/// last-resort prekey here, or the fallback key on the account.
fn reusable_waiting<K: Kem>(store: &PrekeyStore<K>, account: &Account) -> bool {
    let unpublished = store.unpublished_ids();
    store
        .current_last_resort_id()
        .is_some_and(|id| unpublished.iter().any(|u| u == id))
        || !account.fallback_key().is_empty()
}

/// The current pair exists and both its keys are published.
fn pair_published<K: Kem>(store: &PrekeyStore<K>, account: &Account) -> bool {
    store.current_last_resort_id().is_some() && !reusable_waiting(store, account)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{REUSABLE_GRACE_SECS, REUSABLE_MAX_AGE_SECS, SUPPLY_TARGET};

    const NOW: u64 = 1_800_000_000;
    const BOTH: &[&str] = &[KEM_KEY_ALGORITHM, SIGNED_CURVE25519];

    fn device() -> (Account, PrekeyStore) {
        let mut account = Account::new();
        let store = new_device(&mut account, NOW).unwrap();
        (account, store)
    }

    fn publish(store: &mut PrekeyStore, account: &mut Account) {
        store.mark_published().unwrap();
        account.mark_keys_as_published();
    }

    #[test]
    fn a_new_device_has_the_supply_and_a_pair_to_upload() {
        let (account, store) = device();
        let up = upload_objects(&store, &account, "@a:x", "A").unwrap();
        assert_eq!(up.one_time_keys.len(), SUPPLY_TARGET);
        assert_eq!(up.fallback_keys.len(), 1);
        let (name, lr) = up.fallback_keys.iter().next().unwrap();
        assert_eq!(lr["fallback"], Value::Bool(true));
        assert_eq!(
            name,
            &format!(
                "{KEM_KEY_ALGORITHM}:{}",
                store.current_last_resort_id().unwrap()
            )
        );
        assert!(up
            .one_time_keys
            .values()
            .all(|o| o.get("fallback").is_none()));
        assert_eq!(account.fallback_key().len(), 1);
        store.check_consistency(&account).unwrap();
    }

    #[test]
    fn the_supply_is_topped_up_below_25_only_once_nothing_waits() {
        let (mut account, mut store) = device();
        // Waiting for upload: nothing new, whatever the home says.
        let done = on_report(&mut store, &mut account, Some(0), Some(BOTH), NOW).unwrap();
        assert_eq!(done, Upkeep::default());
        publish(&mut store, &mut account);
        for (reported, made) in [(50, 0), (25, 0), (24, 26), (0, 50)] {
            let done = on_report(&mut store, &mut account, Some(reported), None, NOW).unwrap();
            assert_eq!(done.generated, made, "{reported}");
            let up = upload_objects(&store, &account, "@a:x", "A").unwrap();
            assert_eq!(up.one_time_keys.len(), made);
            assert!(up.fallback_keys.is_empty());
            publish(&mut store, &mut account);
        }
        // No count, no change.
        let done = on_report(&mut store, &mut account, None, None, NOW).unwrap();
        assert_eq!(done.generated, 0);
    }

    #[test]
    fn a_handed_out_reusable_key_rotates_the_pair_once_published() {
        let (mut account, mut store) = device();
        // Unpublished: the home's list is about an older pair.
        let done = on_report(&mut store, &mut account, None, Some(&[]), NOW).unwrap();
        assert!(!done.marked_used && done.rotated.is_none());
        publish(&mut store, &mut account);
        let first = store.current_last_resort_id().unwrap().to_owned();
        let done = on_report(&mut store, &mut account, None, Some(BOTH), NOW).unwrap();
        assert_eq!(done, Upkeep::default());
        for unused in [&[SIGNED_CURVE25519][..], &[KEM_KEY_ALGORITHM][..]] {
            let before = store.current_last_resort_id().unwrap().to_owned();
            let done = on_report(&mut store, &mut account, None, Some(unused), NOW).unwrap();
            assert!(done.marked_used);
            assert_eq!(done.rotated, Some(RotationReason::Used));
            assert_ne!(store.current_last_resort_id().unwrap(), before);
            assert_eq!(
                store.last_resort_ids(),
                vec![
                    before.clone(),
                    store.current_last_resort_id().unwrap().to_owned()
                ]
            );
            store.check_consistency(&account).unwrap();
            // The new pair waits for upload; a report now changes nothing.
            let done = on_report(&mut store, &mut account, None, Some(&[]), NOW).unwrap();
            assert!(!done.marked_used && done.rotated.is_none());
            publish(&mut store, &mut account);
        }
        assert!(!store.last_resort_ids().contains(&first));
    }

    #[test]
    fn the_pair_rotates_after_7_days_and_the_old_one_goes_after_14() {
        let (mut account, mut store) = device();
        publish(&mut store, &mut account);
        let first = store.current_last_resort_id().unwrap().to_owned();
        assert_eq!(
            upkeep(&mut store, &mut account, NOW + REUSABLE_MAX_AGE_SECS - 1).unwrap(),
            Upkeep::default()
        );
        let t1 = NOW + REUSABLE_MAX_AGE_SECS;
        let done = upkeep(&mut store, &mut account, t1).unwrap();
        assert_eq!(done.rotated, Some(RotationReason::Expired));
        let second = store.current_last_resort_id().unwrap().to_owned();
        assert_eq!(store.last_resort_ids(), vec![first.clone(), second.clone()]);
        publish(&mut store, &mut account);
        // The previous pair is kept through its grace...
        let done = upkeep(&mut store, &mut account, t1 + REUSABLE_MAX_AGE_SECS - 1).unwrap();
        assert_eq!(done, Upkeep::default());
        assert_eq!(store.last_resort_ids(), vec![first.clone(), second.clone()]);
        // ...and erased when it ends. (Online, the next 7-day rotation comes
        // first and erases it then, as at most two pairs are held; this is a
        // device that was offline since.)
        let done = upkeep(&mut store, &mut account, t1 + REUSABLE_GRACE_SECS).unwrap();
        assert_eq!(done.erased, Some(first));
        assert_eq!(done.rotated, Some(RotationReason::Expired));
        let third = store.current_last_resort_id().unwrap().to_owned();
        assert_eq!(store.last_resort_ids(), vec![second, third]);
        store.check_consistency(&account).unwrap();
    }

    #[test]
    fn a_due_rotation_waits_for_the_upload() {
        let (mut account, mut store) = device();
        let done = upkeep(&mut store, &mut account, NOW + REUSABLE_MAX_AGE_SECS).unwrap();
        assert_eq!(done.waiting_for_upload, Some(RotationReason::Expired));
        assert_eq!(done.rotated, None);
        publish(&mut store, &mut account);
        let done = upkeep(&mut store, &mut account, NOW + REUSABLE_MAX_AGE_SECS).unwrap();
        assert_eq!(done.rotated, Some(RotationReason::Expired));
    }

    #[test]
    fn an_existing_account_with_a_fallback_key_needs_retirement() {
        let mut account = Account::new();
        let store: PrekeyStore = PrekeyStore::for_existing_account(&account).unwrap();
        assert!(!store.needs_retirement());
        assert_eq!(store.rotation_due(NOW), Some(RotationReason::Missing));

        account.generate_fallback_key();
        let mut store: PrekeyStore = PrekeyStore::for_existing_account(&account).unwrap();
        assert!(store.needs_retirement());
        assert_eq!(
            store.rotation_due(NOW),
            Some(RotationReason::NeedsRetirement)
        );
        assert_eq!(
            upkeep(&mut store, &mut account, NOW).unwrap_err(),
            Error::NeedsRetirement
        );
        assert_eq!(
            on_report(&mut store, &mut account, Some(0), Some(&[]), NOW).unwrap_err(),
            Error::NeedsRetirement
        );
        // The supply is still topped up; the pair waits for the retirement.
        assert_eq!(store.len(), SUPPLY_TARGET);
        store.retire_after_restore(&mut account, NOW).unwrap();
        assert!(!store.needs_retirement());
        store.check_consistency(&account).unwrap();
        let up = upload_objects(&store, &account, "@a:x", "A").unwrap();
        assert_eq!(
            (up.one_time_keys.len(), up.fallback_keys.len()),
            (SUPPLY_TARGET, 1)
        );
    }
}
