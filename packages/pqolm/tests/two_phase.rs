//! The responder's two phases: `create_inbound` reads the account and the
//! prekey store and returns a pending exchange; the caller persists it and
//! then commits. Nothing is spent until the commit, a pending exchange that
//! is dropped (a failed write) spends nothing, memory after the commit is
//! exactly what was persisted, and two commits from one state cannot both
//! succeed.
mod common;

use common::*;
use pqolm::*;
use vodozemac::olm::{Account, Session};

const COMBINATIONS: [(bool, bool); 4] =
    [(false, false), (true, false), (false, true), (true, true)];

#[test]
fn nothing_is_spent_until_the_commit_and_the_pending_state_is_exactly_step_11() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let before = spendable(&bob, &id);
        let otks = bob.acct.stored_one_time_key_count();
        let held = bob.store.len();

        let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        assert_eq!(spendable(&bob, &id), before, "LR={lr} FB={fb}: nothing yet");
        assert_eq!(
            p.changes(),
            &InboundChanges {
                removed_one_time_key: (!fb).then_some(m.one_time_key()),
                erased_kem_prekey: (!lr).then(|| id.clone()),
                replay_entry: p.changes().replay_entry.clone().filter(|_| lr),
                reusable_keys_used: lr || fb,
            }
        );
        assert_eq!(p.changes().replay_entry.is_some(), lr);
        if let Some((kid, _)) = &p.changes().replay_entry {
            assert_eq!(kid, &id);
        }
        assert_eq!(
            (p.record().kem_last_resort, p.record().one_time_fallback),
            (lr, fb)
        );

        // The state to persist is step 11's.
        let (acct, store) = unpickle_device::<pqolm::kem::DefaultKem>(p.device_pickle()).unwrap();
        assert_eq!(acct.stored_one_time_key_count(), otks - usize::from(!fb));
        assert_eq!(store.len(), held - usize::from(!lr));
        assert_eq!(store.replay_record_len(&id), usize::from(lr));
        assert_eq!(
            store.rotation_due(NOW),
            Some(if lr || fb {
                RotationReason::Used
            } else {
                RotationReason::Missing
            })
        );
        assert_eq!(
            *p.prekey_store_pickle().to_json().unwrap(),
            *store.pickle().to_json().unwrap()
        );
        assert_eq!(
            serde_json::to_string(&p.account_pickle()).unwrap(),
            serde_json::to_string(&acct.pickle()).unwrap()
        );
        let persisted = pickle_device(&acct, &store).to_json().unwrap();

        // The commit puts exactly that into memory.
        let i = p.commit(&mut bob.acct, &mut bob.store).unwrap();
        assert_eq!(i.plaintext.as_slice(), b"room key");
        assert_eq!(
            *pickle_device(&bob.acct, &bob.store).to_json().unwrap(),
            *persisted,
            "LR={lr} FB={fb}: memory after the commit is what was persisted"
        );
    }
}

#[test]
fn a_dropped_pending_exchange_spends_nothing_and_the_message_opens_later() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let before = spendable(&bob, &id);
        // The caller's transaction fails: the pending value is dropped.
        let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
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
fn two_pending_exchanges_from_one_state_cannot_both_commit() {
    // The same first message accepted twice before either commits (two
    // workers on one store without the caller's lock): the second commit is
    // refused, so the message is accepted once.
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let first = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let second = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        first.commit(&mut bob.acct, &mut bob.store).unwrap();
        let after = spendable(&bob, &id);
        assert_eq!(
            second
                .commit(&mut bob.acct, &mut bob.store)
                .map(|_| ())
                .unwrap_err(),
            Error::Stale,
            "LR={lr} FB={fb}"
        );
        assert_eq!(
            spendable(&bob, &id),
            after,
            "the refused commit changed nothing"
        );
    }
}

type Change = Box<dyn Fn(&mut Dev)>;

#[test]
fn a_commit_after_any_other_change_is_stale() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, true, false);
    let changes: Vec<Change> = vec![
        Box::new(|b| {
            b.acct.generate_one_time_keys(1);
        }),
        Box::new(|b| {
            b.store.generate_one_time_prekey(NOW).unwrap();
        }),
        Box::new(|b| b.store.mark_reusable_keys_used()),
        Box::new(|b| {
            b.store.rotate_reusable_keys(&mut b.acct, NOW).unwrap();
        }),
    ];
    for change in changes {
        let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        change(&mut bob);
        let before = spendable(&bob, &id);
        assert_eq!(
            p.commit(&mut bob.acct, &mut bob.store)
                .map(|_| ())
                .unwrap_err(),
            Error::Stale
        );
        assert_eq!(spendable(&bob, &id), before);
    }
    // Against another device altogether.
    let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    let mut other = Dev::new("@b:y", "B");
    assert_eq!(
        p.commit(&mut other.acct, &mut other.store)
            .map(|_| ())
            .unwrap_err(),
        Error::Stale
    );
}

#[test]
fn a_crash_between_the_write_and_the_commit_comes_back_as_committed() {
    // The transaction wrote the pending state and the process died before
    // the commit: the restored device has spent the keys and has the session.
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (mut o, m, id) = start(&alice, &mut bob, lr, fb);
        let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let written = (
            p.device_pickle().to_json().unwrap(),
            serde_json::to_string(&p.session_pickle()).unwrap(),
            serde_json::to_string(p.record()).unwrap(),
        );
        drop((p, bob.acct, bob.store)); // the crash

        let (acct, store) = unpickle_device(DevicePickle::from_json(&written.0).unwrap()).unwrap();
        let mut restored = Dev {
            acct,
            store,
            user: "@b:y".into(),
            device: "B".into(),
        };
        assert_eq!(
            accept(&alice, &mut restored, &m, &id, &o.kem_ciphertext).unwrap_err(),
            if lr {
                Error::Replay
            } else {
                Error::UnknownKemPrekey
            },
            "LR={lr} FB={fb}: the restored device does not accept it again"
        );
        let mut session = Session::from_pickle(serde_json::from_str(&written.1).unwrap());
        let record: SessionRecord = serde_json::from_str(&written.2).unwrap();
        assert_eq!((record.kem_last_resort, record.one_time_fallback), (lr, fb));
        let next = o.session.encrypt("second").unwrap();
        assert_eq!(session.decrypt(&next).unwrap(), b"second");
    }
}

#[test]
fn a_crash_before_the_write_loses_nothing() {
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, false, false);
    let durable = pickle_device(&bob.acct, &bob.store).to_json().unwrap();
    let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    drop((p, bob.acct, bob.store)); // the crash, before anything was written
    let (acct, store): (Account, PrekeyStore) =
        unpickle_device(DevicePickle::from_json(&durable).unwrap()).unwrap();
    let mut restored = Dev {
        acct,
        store,
        user: "@b:y".into(),
        device: "B".into(),
    };
    let i = accept(&alice, &mut restored, &m, &id, &o.kem_ciphertext).unwrap();
    assert_eq!(i.plaintext.as_slice(), b"room key");
}

#[test]
fn a_used_reusable_pair_is_marked_only_for_the_current_pair() {
    // An exchange under the previous pair (in its grace period) does not mark
    // the current pair used.
    let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
    let (o, m, id) = start(&alice, &mut bob, true, true);
    bob.store.rotate_reusable_keys(&mut bob.acct, NOW).unwrap();
    bob.acct.mark_keys_as_published();
    let p = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
    assert!(!p.changes().reusable_keys_used);
    p.commit(&mut bob.acct, &mut bob.store).unwrap();
    assert_eq!(bob.store.rotation_due(NOW), None);
    assert_eq!(bob.store.replay_record_len(&id), 1);
}
