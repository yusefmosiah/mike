//! The responder's phases: `create_inbound` reads the account and the
//! prekey store and returns a pending exchange; `prepare` checks it against
//! the state the caller is about to write and gives the state to persist;
//! the caller checks `is_current`, writes with a compare-and-swap on the
//! store's generation, and commits.
//!
//! Nothing is spent until the commit; a dropped exchange spends nothing;
//! memory after the commit is exactly what was written; a stale commit hands
//! the exchange back with its plaintext; and two exchanges from one state,
//! following the documented order, are each accepted exactly once, whether
//! they meet in one process or in two.
mod common;

use common::*;
use pqolm::*;
use vodozemac::olm::{Account, Session};

const COMBINATIONS: [(bool, bool); 4] =
    [(false, false), (true, false), (false, true), (true, true)];

/// The caller's durable storage: the device pickle and the sessions written
/// with it, and a write that succeeds only if the stored generation is the
/// one the state was prepared from (the compare-and-swap README describes).
struct Disk {
    device: String,
    generation: u64,
    sessions: Vec<(String, SessionRecord)>,
}

#[derive(Debug, PartialEq, Eq)]
struct GenerationMoved;

impl Disk {
    fn of(bob: &Dev) -> Disk {
        Disk {
            device: pickle_device(&bob.acct, &bob.store)
                .to_json()
                .unwrap()
                .to_string(),
            generation: bob.store.generation(),
            sessions: Vec::new(),
        }
    }
    /// Step 2 of the protocol: one transaction, compare-and-swap.
    fn write(&mut self, p: &PreparedInbound, store: &PrekeyStore) -> Result<(), GenerationMoved> {
        if self.generation != p.base_generation() {
            return Err(GenerationMoved);
        }
        self.device = p
            .device_pickle(store)
            .unwrap()
            .to_json()
            .unwrap()
            .to_string();
        self.generation = p.generation();
        self.sessions.push((
            serde_json::to_string(&p.session_pickle()).unwrap(),
            p.record().clone(),
        ));
        Ok(())
    }
    /// A process (re)loading the stored state.
    fn load(&self, user: &str, device: &str) -> Dev {
        let (acct, store) =
            unpickle_device(DevicePickle::from_json(&self.device).unwrap()).unwrap();
        Dev {
            acct,
            store,
            user: user.into(),
            device: device.into(),
        }
    }
}

/// The documented order, for one exchange, in one process holding its lock:
/// prepare, check `is_current`, write with compare-and-swap, commit. On a
/// stale state or a failed write: reload the stored state and prepare again.
fn accept_following_the_protocol(
    bob: &mut Dev,
    disk: &mut Disk,
    mut pending: PendingInbound,
) -> Result<Inbound, Error> {
    for _ in 0..3 {
        let prepared = match pending.prepare(&bob.acct, &bob.store) {
            Ok(p) => p,
            Err((e, _)) => return Err(e),
        };
        // Step 1: immediately before the write.
        if !prepared.is_current(&bob.acct, &bob.store) {
            pending = prepared.into_pending();
            *bob = disk.load(&bob.user, &bob.device);
            continue;
        }
        // Step 2.
        if disk.write(&prepared, &bob.store).is_err() {
            pending = prepared.into_pending();
            *bob = disk.load(&bob.user, &bob.device);
            continue;
        }
        // Step 3.
        return prepared
            .commit(&mut bob.acct, &mut bob.store)
            .map_err(|(e, _)| e);
    }
    panic!("no progress")
}

fn refused_as_duplicate(e: &Error) -> bool {
    matches!(
        e,
        Error::Replay | Error::UnknownKemPrekey | Error::UnknownOneTimeKey
    )
}

/// The reviewer's probe, kept: two different first messages A and B are
/// accepted from one state. Following the documented order, A is accepted
/// once, B is accepted once with its plaintext, and after a reload from
/// storage neither is accepted again.
#[test]
fn two_exchanges_from_one_state_in_one_process_are_each_accepted_once() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let carol = Dev::new("@c:x", "C");
        let (oa, ma, ida) = start(&alice, &mut bob, lr, fb);
        let (ob, mb, idb) = start(&carol, &mut bob, lr, fb);
        let mut disk = Disk::of(&bob);
        let base = disk.generation;

        // Both read from the same state, before either commits.
        let pa = pending(&alice, &bob, &ma, &ida, &oa.kem_ciphertext).unwrap();
        let pb = pending(&carol, &bob, &mb, &idb, &ob.kem_ciphertext).unwrap();
        let pb = pb
            .prepare(&bob.acct, &bob.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(pb.base_generation(), base);

        // A goes through.
        let a = accept_following_the_protocol(&mut bob, &mut disk, pa).unwrap();
        assert_eq!(a.plaintext.as_slice(), b"room key");
        assert_eq!(disk.generation, base + 1);

        // B's prepared state is now stale: the check before the write says
        // so, and the state it would write cannot be had any more.
        assert!(!pb.is_current(&bob.acct, &bob.store), "LR={lr} FB={fb}");
        assert_eq!(pb.device_pickle(&bob.store).unwrap_err(), Error::Stale);
        assert_eq!(disk.write(&pb, &bob.store), Err(GenerationMoved));
        // A commit without a write is refused and hands B back, plaintext unread.
        let pb = match pb.commit(&mut bob.acct, &mut bob.store) {
            Err((Error::Stale, pb)) => pb,
            other => panic!("LR={lr} FB={fb}: {:?}", other.map(|_| ())),
        };

        // Recovery: prepare B again on the current state.
        let b = accept_following_the_protocol(&mut bob, &mut disk, pb.into_pending()).unwrap();
        assert_eq!(
            b.plaintext.as_slice(),
            b"room key",
            "B's plaintext is not lost"
        );
        assert_eq!(disk.generation, base + 2);
        assert_eq!(disk.sessions.len(), 2);

        // Memory is what was written.
        assert_eq!(
            *pickle_device(&bob.acct, &bob.store).to_json().unwrap(),
            disk.device
        );
        // After a reload, neither is accepted again.
        let mut reloaded = disk.load("@b:y", "B");
        for (from, m, id, o) in [(&alice, &ma, &ida, &oa), (&carol, &mb, &idb, &ob)] {
            let e = accept(from, &mut reloaded, m, id, &o.kem_ciphertext).unwrap_err();
            assert!(refused_as_duplicate(&e), "LR={lr} FB={fb}: {e:?}");
        }
        if lr {
            assert_eq!(reloaded.store.replay_record_len(&ida), 2);
        }
    }
}

/// The same two exchanges, in two processes that loaded the same stored
/// state: each process's own memory says its exchange is current, so the
/// compare-and-swap on the stored generation is what refuses the second
/// write. The second process reloads and reruns `create_inbound` for the
/// same message: success for B, and a refusal for a true duplicate of A.
#[test]
fn two_exchanges_from_one_stored_state_in_two_processes_are_each_accepted_once() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let carol = Dev::new("@c:x", "C");
        let (oa, ma, ida) = start(&alice, &mut bob, lr, fb);
        let (ob, mb, idb) = start(&carol, &mut bob, lr, fb);
        let mut disk = Disk::of(&bob);
        let mut one = disk.load("@b:y", "B");
        let mut two = disk.load("@b:y", "B");

        let pa = prepared(&alice, &one, &ma, &ida, &oa.kem_ciphertext).unwrap();
        let pb = prepared(&carol, &two, &mb, &idb, &ob.kem_ciphertext).unwrap();
        // The same message A, received by the second process too.
        let pa2 = prepared(&alice, &two, &ma, &ida, &oa.kem_ciphertext).unwrap();

        assert!(pa.is_current(&one.acct, &one.store));
        disk.write(&pa, &one.store).unwrap();
        let a = pa
            .commit(&mut one.acct, &mut one.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(a.plaintext.as_slice(), b"room key");

        // Process two: its memory is current, the stored state is not.
        assert!(pb.is_current(&two.acct, &two.store));
        assert_eq!(disk.write(&pb, &two.store), Err(GenerationMoved));
        assert_eq!(disk.write(&pa2, &two.store), Err(GenerationMoved));
        // Recovery: reload and rerun create_inbound for the same message.
        two = disk.load("@b:y", "B");
        let again = pending(&carol, &two, &mb, &idb, &ob.kem_ciphertext).unwrap();
        let b = accept_following_the_protocol(&mut two, &mut disk, again).unwrap();
        assert_eq!(b.plaintext.as_slice(), b"room key", "LR={lr} FB={fb}");
        let dup = pending(&alice, &two, &ma, &ida, &oa.kem_ciphertext).unwrap_err();
        assert!(refused_as_duplicate(&dup), "LR={lr} FB={fb}: {dup:?}");
        // The duplicate's own prepared value, prepared again, is refused too.
        let (e, _) = pa2
            .into_pending()
            .prepare(&two.acct, &two.store)
            .unwrap_err();
        assert!(refused_as_duplicate(&e), "LR={lr} FB={fb}: {e:?}");
        assert_eq!(disk.sessions.len(), 2, "two sessions, one each");
        drop(one);
    }
}

#[test]
fn nothing_is_spent_until_the_commit_and_the_prepared_state_is_exactly_step_11() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let before = spendable(&bob, &id);
        let otks = bob.acct.stored_one_time_key_count();
        let held = bob.store.len();

        let p = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        assert_eq!(spendable(&bob, &id), before, "LR={lr} FB={fb}: nothing yet");
        assert_eq!(p.base_generation(), bob.store.generation());
        assert_eq!(p.generation(), bob.store.generation() + 1);
        let tag = p.changes().replay_entry.as_ref().map(|e| e.tag);
        assert_eq!(
            p.changes(),
            &InboundChanges {
                removed_one_time_key: (!fb).then_some(m.one_time_key()),
                erased_kem_prekey: (!lr).then(|| id.clone()),
                replay_entry: tag.map(|tag| ReplayEntry {
                    kem_key_id: id.clone(),
                    tag
                }),
                reusable_keys_used: lr || fb,
            }
        );
        assert_eq!(tag.is_some(), lr);
        assert_eq!(
            (p.record().kem_last_resort, p.record().one_time_fallback),
            (lr, fb)
        );

        // The state to persist is step 11's.
        let (acct, store): (Account, PrekeyStore) =
            unpickle_device(p.device_pickle(&bob.store).unwrap()).unwrap();
        assert_eq!(acct.stored_one_time_key_count(), otks - usize::from(!fb));
        assert_eq!(store.len(), held - usize::from(!lr));
        assert_eq!(store.replay_record_len(&id), usize::from(lr));
        assert_eq!(store.generation(), p.generation());
        assert_eq!(
            store.rotation_due(NOW),
            Some(if lr || fb {
                RotationReason::Used
            } else {
                RotationReason::Missing
            })
        );
        assert_eq!(
            *p.prekey_store_pickle(&bob.store)
                .unwrap()
                .to_json()
                .unwrap(),
            *store.pickle().to_json().unwrap()
        );
        assert_eq!(
            *p.prekey_store_pickle_without_replay().to_json().unwrap(),
            *store.pickle_without_replay().to_json().unwrap()
        );
        assert_eq!(
            serde_json::to_string(&p.account_pickle()).unwrap(),
            serde_json::to_string(&acct.pickle()).unwrap()
        );
        let persisted = pickle_device(&acct, &store).to_json().unwrap();

        // The commit puts exactly that into memory.
        assert!(p.is_current(&bob.acct, &bob.store));
        let i = p
            .commit(&mut bob.acct, &mut bob.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(i.plaintext.as_slice(), b"room key");
        assert_eq!(
            *pickle_device(&bob.acct, &bob.store).to_json().unwrap(),
            *persisted,
            "LR={lr} FB={fb}: memory after the commit is what was persisted"
        );
    }
}

#[test]
fn a_dropped_exchange_spends_nothing_and_the_message_opens_later() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let before = spendable(&bob, &id);
        // Dropped while pending, and dropped once prepared (the caller's
        // transaction failed).
        let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let shown = format!("{p:?}");
        assert!(
            !shown.contains("room key"),
            "no plaintext in Debug: {shown}"
        );
        drop(p);
        let p = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let shown = format!("{p:?}");
        assert!(
            !shown.contains("room key"),
            "no plaintext in Debug: {shown}"
        );
        drop(p);
        assert_eq!(spendable(&bob, &id), before, "LR={lr} FB={fb}");
        let i = accept(&alice, &mut bob, &m, &id, &o.kem_ciphertext).unwrap();
        assert_eq!(i.plaintext.as_slice(), b"room key");
    }
}

#[test]
fn the_same_message_prepared_twice_from_one_state_commits_once() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let first = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let second = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        first
            .commit(&mut bob.acct, &mut bob.store)
            .map_err(|(e, _)| e)
            .unwrap();
        let after = spendable(&bob, &id);
        let (e, second) = second.commit(&mut bob.acct, &mut bob.store).unwrap_err();
        assert_eq!(e, Error::Stale, "LR={lr} FB={fb}");
        assert_eq!(
            spendable(&bob, &id),
            after,
            "the refused commit changed nothing"
        );
        // Prepared again, it is what it is: a duplicate.
        let (e, _) = second
            .into_pending()
            .prepare(&bob.acct, &bob.store)
            .unwrap_err();
        assert!(refused_as_duplicate(&e), "LR={lr} FB={fb}: {e:?}");
    }
}

#[test]
fn a_commit_after_its_own_write_and_a_reload_releases_the_plaintext_once() {
    // The write landed; memory then went out of step (here: replaced by
    // another copy). The caller reloads what it wrote and commits again:
    // the plaintext is released and nothing is changed. Another prepared
    // value of the same message, whose write did not land, is refused there.
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let mut disk = Disk::of(&bob);
        let mine = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let other = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        assert_eq!(mine.generation(), other.generation());
        disk.write(&mine, &bob.store).unwrap();
        bob.store.record_account_change().unwrap(); // memory moves on
        let (e, mine) = mine.commit(&mut bob.acct, &mut bob.store).unwrap_err();
        assert_eq!(e, Error::Stale);
        let mut reloaded = disk.load("@b:y", "B");
        let before = spendable(&reloaded, &id);
        let (e, other) = other
            .commit(&mut reloaded.acct, &mut reloaded.store)
            .unwrap_err();
        assert_eq!(e, Error::Stale, "LR={lr} FB={fb}: not its write");
        let i = mine
            .commit(&mut reloaded.acct, &mut reloaded.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(i.plaintext.as_slice(), b"room key");
        assert_eq!(spendable(&reloaded, &id), before, "nothing changed");
        drop(other);
    }
}

type Change = Box<dyn Fn(&mut Dev)>;

#[test]
fn an_exchange_prepared_against_another_device_is_refused() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, true, false);
    let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    let other = Dev::new("@b:y", "B");
    let (e, p) = p.prepare(&other.acct, &other.store).unwrap_err();
    assert_eq!(e, Error::Inconsistent("identity key"));
    // And against its own device it still goes through.
    let p = p
        .prepare(&bob.acct, &bob.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert!(!p.is_current(&other.acct, &other.store));
    p.commit(&mut bob.acct, &mut bob.store)
        .map_err(|(e, _)| e)
        .unwrap();
}

#[test]
fn each_kind_of_change_makes_a_prepared_exchange_stale() {
    // One fresh exchange per change, so every change is checked.
    let kinds: Vec<(&str, Change)> = vec![
        (
            "recorded account change",
            Box::new(|b| {
                b.acct.generate_one_time_keys(1);
                b.store.record_account_change().unwrap();
            }),
        ),
        (
            "unrecorded account change",
            Box::new(|b| {
                b.acct.generate_one_time_keys(1);
            }),
        ),
        (
            "one-time prekey",
            Box::new(|b| {
                b.store.generate_one_time_prekey(NOW).unwrap();
            }),
        ),
        (
            "marked used",
            Box::new(|b| b.store.mark_reusable_keys_used().unwrap()),
        ),
        (
            "rotation",
            Box::new(|b| {
                b.store.rotate_reusable_keys(&mut b.acct, NOW).unwrap();
            }),
        ),
    ];
    for (name, change) in kinds {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, true, false);
        let p = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        change(&mut bob);
        assert!(!p.is_current(&bob.acct, &bob.store), "{name}");
        let before = spendable(&bob, &id);
        let (e, p) = p.commit(&mut bob.acct, &mut bob.store).unwrap_err();
        assert_eq!(e, Error::Stale, "{name}");
        assert_eq!(spendable(&bob, &id), before, "{name}: nothing changed");
        let otks = bob.acct.stored_one_time_key_count();
        let p = p
            .into_pending()
            .prepare(&bob.acct, &bob.store)
            .map_err(|(e, _)| e)
            .unwrap();
        let i = p
            .commit(&mut bob.acct, &mut bob.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(i.plaintext.as_slice(), b"room key", "{name}");
        assert_eq!(
            bob.acct.stored_one_time_key_count(),
            otks - 1,
            "{name}: the change is kept"
        );
    }
}

#[test]
fn a_crash_between_the_write_and_the_commit_comes_back_as_committed() {
    // The transaction wrote the prepared state and the process died before
    // the commit: the restored device has spent the keys and has the session.
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (mut o, m, id) = start(&alice, &mut bob, lr, fb);
        let mut disk = Disk::of(&bob);
        let p = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        disk.write(&p, &bob.store).unwrap();
        drop((p, bob.acct, bob.store)); // the crash

        let mut restored = disk.load("@b:y", "B");
        assert_eq!(
            accept(&alice, &mut restored, &m, &id, &o.kem_ciphertext).unwrap_err(),
            if lr {
                Error::Replay
            } else {
                Error::UnknownKemPrekey
            },
            "LR={lr} FB={fb}: the restored device does not accept it again"
        );
        let (session, record) = &disk.sessions[0];
        let mut session = Session::from_pickle(serde_json::from_str(session).unwrap());
        assert_eq!((record.kem_last_resort, record.one_time_fallback), (lr, fb));
        let next = o.session.encrypt("second").unwrap();
        assert_eq!(session.decrypt(&next).unwrap(), b"second");
    }
}

#[test]
fn a_crash_before_the_write_loses_nothing() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, false, false);
    let disk = Disk::of(&bob);
    let p = prepared(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    drop((p, bob.acct, bob.store)); // the crash, before anything was written
    let mut restored = disk.load("@b:y", "B");
    let i = accept(&alice, &mut restored, &m, &id, &o.kem_ciphertext).unwrap();
    assert_eq!(i.plaintext.as_slice(), b"room key");
}

#[test]
fn a_used_reusable_pair_is_marked_only_for_the_current_pair() {
    // An exchange under the previous pair (in its grace period) does not mark
    // the current pair used, and whether it does is decided at prepare time.
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, true, true);
    let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    bob.store.rotate_reusable_keys(&mut bob.acct, NOW).unwrap();
    bob.acct.mark_keys_as_published();
    let p = p
        .prepare(&bob.acct, &bob.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert!(!p.changes().reusable_keys_used);
    p.commit(&mut bob.acct, &mut bob.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert_eq!(bob.store.rotation_due(NOW), None);
    assert_eq!(bob.store.replay_record_len(&id), 1);
}

#[test]
fn the_per_accept_pickle_leaves_the_replay_record_out() {
    // The bounded pickle a prepared exchange gives carries only the count of
    // replay entries; the full pickle grows by exactly one base64'd 32-byte
    // entry per accepted exchange, and the change set names that entry.
    let (carol, mut bob) = (Dev::new("@c:x", "C"), Dev::new("@b:y", "B"));
    let b64 = |n: usize| (32 * n * 4).div_ceil(3);
    let mut id = String::new();
    for n in 1..=4 {
        let (o, m, kid) = start(&carol, &mut bob, true, false);
        id = kid;
        let p = prepared(&carol, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let entry = p.changes().replay_entry.clone().unwrap();
        assert_eq!(entry.kem_key_id, id);
        let lean = p.device_pickle_without_replay().to_json().unwrap();
        let full = p.device_pickle(&bob.store).unwrap().to_json().unwrap();
        // `null` in the lean pickle, a quoted base64 string in the full one.
        assert_eq!(full.len() - lean.len(), b64(n) + 2 - 4, "exchange {n}");
        p.commit(&mut bob.acct, &mut bob.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert!(bob.store.replay_entries().contains(&entry));
    }
    assert_eq!(bob.store.replay_record_len(&id), 4);
}
