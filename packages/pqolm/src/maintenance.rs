//! What a client library does with its prekey store around key upload and
//! sync (sections 5 and 11), so that its own code only reads the clock,
//! passes on what the home reported, and puts the objects into its upload:
//!
//! - [`new_device`]: the store for an account, new or one that has lived
//!   without a store, with the supply of one-time prekeys and a reusable
//!   pair already made, so that the next upload carries both kinds;
//! - [`on_report`]: what the home reports after an upload or in a sync (the
//!   `x.mlkem768` one-time count and the unused fallback kinds): tops up the
//!   supply, marks the reusable pair used, and runs [`upkeep`];
//! - [`upkeep`]: the timers of section 11, driven by the caller's `now`;
//! - [`retire`]: [`PrekeyStore::retire_after_restore`] under the same rule;
//! - [`upload_objects`]: the signed objects to upload, split the way the key
//!   upload carries them;
//! - [`health`]: what a client shows or acts on.
//!
//! **Nothing is made while anything waits for upload.** A successful
//! upload's response marks every prekey held as published
//! ([`PrekeyStore::mark_published`]), as vodozemac marks every key of the
//! account, of every kind, at once. A key made after a request was built
//! would be marked published by that request's response without having been
//! sent, whatever its kind. So no key of any kind is made while any key of
//! any kind is unpublished ([`waiting_for_upload`]: a one-time or
//! last-resort prekey here, a Curve25519 one-time or fallback key on the
//! account). Then, with at most one key upload outstanding at a time, no
//! upload carrying keys is in flight when a key is made, and the next
//! request carries everything made. A due rotation, and a top-up of the
//! supply, wait until the keys already made are uploaded.
//!
//! The rule cannot see requests. If two uploads are outstanding at once (a
//! client library that builds a new request on every call while keys wait),
//! the first one's response can lead to new keys and the second's mark them
//! published unsent. The cost is availability only (peers find fewer keys
//! until the next count tops them up); the full answer, marking only the
//! keys each request carried, is not here.
//!
//! The rule covers the caller's own Curve25519 one-time keys too: it asks
//! [`waiting_for_upload`] once per report, before anything is made, and
//! makes none if it is true. [`on_report`] takes the same answer at its
//! start, so that keys of both kinds made for one report go into the same
//! request. Erasing a pair after its grace makes nothing and is not held
//! back.

use serde_json::{Map, Value};
use vodozemac::olm::Account;

use crate::kem::Kem;
use crate::{
    Error, PrekeyStore, ReusableKeys, RotationReason, KEM_KEY_ALGORITHM, SIGNED_CURVE25519,
};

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

/// The prekeys' state, for a client to show or act on. The functions that
/// keep the prekeys do not fail loudly (a client library's key upkeep
/// does not); this is where what they could not do is read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// The account's fallback keys changed behind the store's back:
    /// nothing rotates until [`retire`] ([`PrekeyStore::needs_retirement`]).
    pub needs_retirement: bool,
    /// Keys are made and not yet published ([`waiting_for_upload`]).
    pub waiting_for_upload: bool,
    /// The last upkeep's or upload's error, as the caller recorded it;
    /// `None` once a later one succeeded.
    pub last_error: Option<Error>,
    /// Reports in a row that found keys waiting for upload, as the caller
    /// counts them ([`health`] gives 0): a pending upload shows 1 or 2, one
    /// that never succeeds keeps growing.
    pub waiting_reports: u64,
    /// A rotation due at the last report and held back until the keys
    /// waiting are uploaded ([`Upkeep::waiting_for_upload`]), as the caller
    /// recorded it ([`health`] gives `None`).
    pub rotation_held_back: Option<RotationReason>,
}

/// The prekeys' [`Health`], with the error the caller last recorded.
pub fn health<K: Kem>(
    store: &PrekeyStore<K>,
    account: &Account,
    last_error: Option<Error>,
) -> Health {
    Health {
        needs_retirement: store.needs_retirement(),
        waiting_for_upload: waiting_for_upload(store, account),
        last_error,
        ..Health::default()
    }
}

/// The store for `account` ([`PrekeyStore::adopt`]) with
/// [`crate::SUPPLY_TARGET`] one-time prekeys: everything the next upload
/// carries. For a new account, and for one that has lived without a store
/// (its current fallback key is kept through the grace period, beside the
/// new pair). Changes `account` only by its new fallback key.
pub fn new_device<K: Kem>(account: &mut Account, now: u64) -> Result<PrekeyStore<K>, Error> {
    let mut store = PrekeyStore::adopt(account, now)?;
    for _ in 0..crate::SUPPLY_TARGET {
        store.generate_one_time_prekey(now)?;
    }
    Ok(store)
}

/// Whether any key is made and not yet published: a prekey here, or a
/// Curve25519 one-time or fallback key on `account`. While it is, an upload
/// may be in flight, and nothing new is made (module documentation).
pub fn waiting_for_upload<K: Kem>(store: &PrekeyStore<K>, account: &Account) -> bool {
    !store.unpublished_ids().is_empty()
        || !account.one_time_keys().is_empty()
        || !account.fallback_key().is_empty()
}

/// What the home reported, after an upload or in a sync.
///
/// - `one_time_count`: the home's count of `x.mlkem768` one-time keys, or
///   `None` if this report says nothing about it. A count the home omits
///   where omission means zero (the key upload response, which always
///   carries the counts; classic sync) is passed as `Some(0)`.
/// - `unused_fallback_kinds`: the key kinds whose fallback key the home
///   still holds unused, or `None` if the report does not say. When the
///   current pair has been published and either kind (`x.mlkem768` or
///   `signed_curve25519`) is missing from the list, the home has handed it
///   out: the pair is marked used, and replaced (section 11).
///
/// Then tops up the one-time supply (section 11's 50/25 rule) and runs
/// [`upkeep`], both only if nothing was waiting for upload when the report
/// came in ([`waiting_for_upload`]). On an error, what was done before it
/// stays done (all in memory; nothing is lost by retrying).
pub fn on_report<K: Kem>(
    store: &mut PrekeyStore<K>,
    account: &mut Account,
    one_time_count: Option<u64>,
    unused_fallback_kinds: Option<&[&str]>,
    now: u64,
) -> Result<Upkeep, Error> {
    let waiting = waiting_for_upload(store, account);
    let mut generated = 0;
    if let Some(reported) = one_time_count {
        if !waiting {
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
    let done = upkeep_with(store, account, now, waiting)?;
    Ok(Upkeep {
        generated,
        marked_used,
        ..done
    })
}

/// Section 11's timers at `now`: erases the previous pair once its 14 days
/// of grace are over, and replaces the current pair when
/// [`PrekeyStore::rotation_due`] says so (missing, used, its replay record
/// full, or 7 days old), unless a key is waiting for upload
/// ([`waiting_for_upload`]; module documentation).
///
/// In the [`PrekeyStore::needs_retirement`] state nothing is rotated or
/// erased and this is [`Error::NeedsRetirement`]: only [`retire`] runs then,
/// and whether to call it is the caller's (after a restore, or when one
/// cannot be ruled out).
pub fn upkeep<K: Kem>(
    store: &mut PrekeyStore<K>,
    account: &mut Account,
    now: u64,
) -> Result<Upkeep, Error> {
    let waiting = waiting_for_upload(store, account);
    upkeep_with(store, account, now, waiting)
}

fn upkeep_with<K: Kem>(
    store: &mut PrekeyStore<K>,
    account: &mut Account,
    now: u64,
    waiting: bool,
) -> Result<Upkeep, Error> {
    if store.needs_retirement() {
        return Err(Error::NeedsRetirement);
    }
    let mut done = Upkeep {
        erased: store.erase_expired_reusable_keys(account, now)?,
        ..Upkeep::default()
    };
    if let Some(reason) = store.rotation_due(now) {
        if waiting {
            done.waiting_for_upload = Some(reason);
        } else {
            store.rotate_reusable_keys(account, now)?;
            done.rotated = Some(reason);
        }
    }
    Ok(done)
}

/// [`PrekeyStore::retire_after_restore`], refused with
/// [`Error::WaitingForUpload`] while a key is waiting for upload (the new
/// pair could otherwise be marked published without having been sent).
pub fn retire<K: Kem>(
    store: &mut PrekeyStore<K>,
    account: &mut Account,
    now: u64,
) -> Result<ReusableKeys, Error> {
    if waiting_for_upload(store, account) {
        return Err(Error::WaitingForUpload);
    }
    store.retire_after_restore(account, now)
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

/// The current pair exists and both its keys are published.
fn pair_published<K: Kem>(store: &PrekeyStore<K>, account: &Account) -> bool {
    let unpublished = store.unpublished_ids();
    store
        .current_last_resort_id()
        .is_some_and(|id| !unpublished.iter().any(|u| u == id))
        && account.fallback_key().is_empty()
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
    fn an_account_without_a_store_keeps_its_fallback_key_through_the_grace() {
        // A classical account: a published fallback key, nothing waiting.
        let mut account = Account::new();
        account.generate_fallback_key();
        account.mark_keys_as_published();
        let old = crate::fallback_keys(&account).unwrap().current.unwrap();
        let mut store: PrekeyStore = new_device(&mut account, NOW).unwrap();
        assert!(!store.needs_retirement());
        store.check_consistency(&account).unwrap();
        let held = crate::fallback_keys(&account).unwrap();
        assert_eq!(held.previous, Some(old));
        assert_ne!(held.current, Some(old));
        // The upload carries the supply and the new pair only: the old
        // fallback key's partner is never uploaded.
        let up = upload_objects(&store, &account, "@a:x", "A").unwrap();
        assert_eq!(
            (up.one_time_keys.len(), up.fallback_keys.len()),
            (SUPPLY_TARGET, 1)
        );
        assert_eq!(account.fallback_key().len(), 1);
        assert_eq!(store.last_resort_ids().len(), 2);
        publish(&mut store, &mut account);
        // Kept as any previous pair is: until the grace ends or, online, the
        // next rotation (7 days) replaces it, whichever comes first.
        let done = upkeep(&mut store, &mut account, NOW + REUSABLE_MAX_AGE_SECS - 1).unwrap();
        assert_eq!(done, Upkeep::default());
        assert!(crate::is_fallback_key(&account, &old).unwrap());
        let done = upkeep(&mut store, &mut account, NOW + REUSABLE_MAX_AGE_SECS).unwrap();
        assert_eq!(done.rotated, Some(RotationReason::Expired));
        assert!(!crate::is_fallback_key(&account, &old).unwrap());
        assert_eq!(store.last_resort_ids().len(), 2);
        store.check_consistency(&account).unwrap();
        // Offline instead: erased when the grace ends.
        let mut account = Account::new();
        account.generate_fallback_key();
        account.mark_keys_as_published();
        let old = crate::fallback_keys(&account).unwrap().current.unwrap();
        let mut store: PrekeyStore = new_device(&mut account, NOW).unwrap();
        let placeholder = store.last_resort_ids()[0].clone();
        publish(&mut store, &mut account);
        store
            .erase_expired_reusable_keys(&mut account, NOW + REUSABLE_GRACE_SECS - 1)
            .unwrap();
        assert!(crate::is_fallback_key(&account, &old).unwrap());
        let erased = store
            .erase_expired_reusable_keys(&mut account, NOW + REUSABLE_GRACE_SECS)
            .unwrap();
        assert_eq!(erased, Some(placeholder));
        assert!(!crate::is_fallback_key(&account, &old).unwrap());
        store.check_consistency(&account).unwrap();
    }

    #[test]
    fn a_changed_account_needs_retirement_and_retire_waits_for_the_upload() {
        let (mut account, mut store) = device();
        publish(&mut store, &mut account);
        // A fallback key made behind the store's back.
        account.generate_fallback_key();
        assert_eq!(
            upkeep(&mut store, &mut account, NOW).unwrap_err(),
            Error::NeedsRetirement
        );
        assert!(store.needs_retirement());
        let h = health(&store, &account, None);
        assert!(h.needs_retirement && h.waiting_for_upload);
        // The new fallback key waits for upload: retiring now could have
        // its pair marked published unsent.
        assert_eq!(
            retire(&mut store, &mut account, NOW).unwrap_err(),
            Error::WaitingForUpload
        );
        assert!(store.needs_retirement());
        account.mark_keys_as_published();
        retire(&mut store, &mut account, NOW).unwrap();
        assert!(!store.needs_retirement());
        store.check_consistency(&account).unwrap();
        let up = upload_objects(&store, &account, "@a:x", "A").unwrap();
        assert_eq!((up.one_time_keys.len(), up.fallback_keys.len()), (0, 1));
    }

    /// The reviewer's probe: the pair rotates, a request carrying only the
    /// pair is in flight, and a sync reporting a low count arrives before
    /// its response. Nothing may be made then, or the response would mark
    /// it published unsent.
    #[test]
    fn nothing_is_made_while_a_request_carrying_the_pair_is_in_flight() {
        let (mut account, mut store) = device();
        publish(&mut store, &mut account);
        let done = on_report(
            &mut store,
            &mut account,
            None,
            Some(&[KEM_KEY_ALGORITHM]),
            NOW,
        )
        .unwrap();
        assert_eq!(done.rotated, Some(RotationReason::Used));
        let r = upload_objects(&store, &account, "@a:x", "A").unwrap();
        assert_eq!((r.one_time_keys.len(), r.fallback_keys.len()), (0, 1));
        // Mid-flight: count 10, both fallback kinds unused.
        let done = on_report(&mut store, &mut account, Some(10), Some(BOTH), NOW).unwrap();
        assert_eq!(done.generated, 0);
        let sent: Vec<&String> = r.fallback_keys.keys().collect();
        let unpublished: Vec<String> = store
            .unpublished_ids()
            .into_iter()
            .map(|id| format!("{KEM_KEY_ALGORITHM}:{id}"))
            .collect();
        assert_eq!(unpublished.iter().collect::<Vec<_>>(), sent);
        // R succeeds; only what it carried was unpublished. The next
        // report tops up.
        publish(&mut store, &mut account);
        let done = on_report(&mut store, &mut account, Some(10), Some(BOTH), NOW).unwrap();
        assert_eq!(done.generated, SUPPLY_TARGET - 10);
    }

    /// The reverse: a request carrying only one-time prekeys is in flight
    /// when a sync reports the pair handed out. The pair is marked used but
    /// not replaced until the request's response.
    #[test]
    fn the_pair_is_not_replaced_while_a_request_carrying_one_time_keys_is_in_flight() {
        let (mut account, mut store) = device();
        publish(&mut store, &mut account);
        let done = on_report(&mut store, &mut account, Some(0), Some(BOTH), NOW).unwrap();
        assert_eq!(done.generated, SUPPLY_TARGET);
        let r = upload_objects(&store, &account, "@a:x", "A").unwrap();
        assert_eq!(
            (r.one_time_keys.len(), r.fallback_keys.len()),
            (SUPPLY_TARGET, 0)
        );
        let pair = store.current_last_resort_id().unwrap().to_owned();
        let done = on_report(&mut store, &mut account, None, Some(&[]), NOW).unwrap();
        assert!(done.marked_used);
        assert_eq!(done.rotated, None);
        assert_eq!(done.waiting_for_upload, Some(RotationReason::Used));
        assert_eq!(store.current_last_resort_id(), Some(pair.as_str()));
        assert!(account.fallback_key().is_empty());
        publish(&mut store, &mut account);
        let done = upkeep(&mut store, &mut account, NOW).unwrap();
        assert_eq!(done.rotated, Some(RotationReason::Used));
        let up = upload_objects(&store, &account, "@a:x", "A").unwrap();
        assert_eq!((up.one_time_keys.len(), up.fallback_keys.len()), (0, 1));
        assert_eq!(account.fallback_key().len(), 1);
    }

    /// The other kind on the account counts as well: an unpublished
    /// Curve25519 one-time or fallback key holds back every prekey.
    #[test]
    fn unpublished_curve25519_keys_hold_back_the_prekeys() {
        let (mut account, mut store) = device();
        publish(&mut store, &mut account);
        account.generate_one_time_keys(1);
        assert!(waiting_for_upload(&store, &account));
        let done = on_report(&mut store, &mut account, Some(0), Some(&[]), NOW).unwrap();
        assert_eq!(done.generated, 0);
        assert_eq!(done.rotated, None);
        assert_eq!(done.waiting_for_upload, Some(RotationReason::Used));
        assert!(store.unpublished_ids().is_empty());
        account.mark_keys_as_published();
        assert!(!waiting_for_upload(&store, &account));
        let done = on_report(&mut store, &mut account, Some(0), Some(BOTH), NOW).unwrap();
        assert_eq!(done.generated, SUPPLY_TARGET);
        assert_eq!(done.rotated, Some(RotationReason::Used));
    }

    /// A home that always reports zero: the prekeys turn over at the cap
    /// and never grow past it (vodozemac's rule for Curve25519 keys).
    #[test]
    fn a_home_reporting_zero_forever_does_not_grow_the_store_past_the_cap() {
        let (mut account, mut store) = device();
        publish(&mut store, &mut account);
        let cycles = crate::MAX_ONE_TIME_PREKEYS / SUPPLY_TARGET + 20;
        for _ in 0..cycles {
            let done = on_report(&mut store, &mut account, Some(0), None, NOW).unwrap();
            assert_eq!(done.generated, SUPPLY_TARGET);
            publish(&mut store, &mut account);
        }
        assert_eq!(
            store.len(),
            crate::MAX_ONE_TIME_PREKEYS + store.last_resort_ids().len()
        );
    }
}
