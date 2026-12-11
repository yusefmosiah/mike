//! The responder's write: `create_inbound` reads the account and the prekey
//! store and returns a pending exchange; a `PreparedBatch` (or, for one
//! message, `PreparedInbound`) folds pending exchanges into one write of the
//! device's state; the caller checks `is_current`, writes in one transaction
//! with a compare-and-swap on the stored generation, and commits. The
//! first message's plaintext may enter that transaction (the room key it
//! carries is stored with the spent keys) and reaches the application only
//! after the commit.
//!
//! The "disk" here is the caller's store, simulated: a lean device pickle,
//! the replay rows, the sessions, and the state derived from each first
//! message's plaintext, all written in one step that succeeds only if the
//! stored generation is the one the write was prepared from.
mod common;

use common::*;
use pqolm::*;
use vodozemac::olm::{Account, OlmMessage, PreKeyMessage, Session};
use zeroize::Zeroizing;

const COMBINATIONS: [(bool, bool); 4] =
    [(false, false), (true, false), (false, true), (true, true)];

/// The caller's durable storage.
#[derive(Clone)]
struct Disk {
    device: String,
    rows: Vec<ReplayEntry>,
    generation: u64,
    sessions: Vec<(String, SessionRecord)>,
    /// What the caller derived from each first message's plaintext (the
    /// room key it carries), written in the same transaction.
    room_keys: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct GenerationMoved;

/// What a write is made of, for either kind of prepared value.
struct Write {
    base: u64,
    generation: u64,
    device: String,
    entries: Vec<(String, SessionRecord, InboundChanges, Zeroizing<Vec<u8>>)>,
}

fn of_batch(b: &PreparedBatch, acct: &Account, store: &PrekeyStore) -> Write {
    Write {
        base: b.base_generation(),
        generation: b.generation(),
        device: b
            .device_pickle_without_replay(acct, store)
            .unwrap()
            .to_json()
            .unwrap()
            .to_string(),
        entries: b
            .entries()
            .iter()
            .map(|e| {
                (
                    serde_json::to_string(&e.session_pickle()).unwrap(),
                    e.record().clone(),
                    e.changes().clone(),
                    e.plaintext_for_durable_write(),
                )
            })
            .collect(),
    }
}

fn of_one(p: &PreparedInbound, acct: &Account, store: &PrekeyStore) -> Write {
    Write {
        base: p.base_generation(),
        generation: p.generation(),
        device: p
            .device_pickle_without_replay(acct, store)
            .unwrap()
            .to_json()
            .unwrap()
            .to_string(),
        entries: vec![(
            serde_json::to_string(&p.session_pickle()).unwrap(),
            p.record().clone(),
            p.changes().clone(),
            p.plaintext_for_durable_write(),
        )],
    }
}

impl Disk {
    fn of(bob: &Dev) -> Disk {
        Disk {
            device: pickle_device_without_replay(&bob.acct, &bob.store)
                .to_json()
                .unwrap()
                .to_string(),
            rows: bob.store.replay_entries(),
            generation: bob.store.generation(),
            sessions: Vec::new(),
            room_keys: Vec::new(),
        }
    }
    /// One transaction: compare-and-swap on the generation, then everything.
    fn write(&mut self, w: Write) -> Result<(), GenerationMoved> {
        if self.generation != w.base {
            return Err(GenerationMoved);
        }
        self.device = w.device;
        self.generation = w.generation;
        for (session, record, changes, plaintext) in w.entries {
            if let Some(row) = changes.replay_entry {
                self.rows.push(row);
            }
            self.sessions.push((session, record));
            self.room_keys
                .push(String::from_utf8(plaintext.to_vec()).unwrap());
        }
        Ok(())
    }
    fn write_batch(&mut self, b: &PreparedBatch, dev: &Dev) -> Result<(), GenerationMoved> {
        self.write(of_batch(b, &dev.acct, &dev.store))
    }
    fn write_one(&mut self, p: &PreparedInbound, dev: &Dev) -> Result<(), GenerationMoved> {
        self.write(of_one(p, &dev.acct, &dev.store))
    }
    /// A process (re)loading the stored state.
    fn load(&self) -> Dev {
        let (acct, store) = unpickle_device_with_replay(
            DevicePickle::from_json(&self.device).unwrap(),
            self.rows.clone(),
        )
        .unwrap();
        assert!(store.replay_rows_to_delete().is_empty());
        Dev {
            acct,
            store,
            user: "@b:y".into(),
            device: "B".into(),
        }
    }
}

/// One first message in flight to bob.
struct Msg {
    from: Dev,
    out: Outbound,
    m: PreKeyMessage,
    kid: String,
}

impl Msg {
    fn new(bob: &mut Dev, name: &str, lr: bool, fb: bool) -> Msg {
        let from = Dev::new(&format!("@{name}:x"), name);
        let (out, m, kid) = start_with(&from, bob, lr, fb, &format!("room key from {name}"));
        Msg { from, out, m, kid }
    }
    fn text(&self) -> String {
        format!("room key from {}", self.from.device)
    }
    fn pending(&self, bob: &Dev) -> Result<PendingInbound, Error> {
        pending(
            &self.from,
            bob,
            &self.m,
            &self.kid,
            &self.out.kem_ciphertext,
        )
    }
    fn prepared(&self, bob: &Dev) -> Result<PreparedInbound, Error> {
        prepared(
            &self.from,
            bob,
            &self.m,
            &self.kid,
            &self.out.kem_ciphertext,
        )
    }
    fn accept(&self, bob: &mut Dev) -> Result<Inbound, Error> {
        accept(
            &self.from,
            bob,
            &self.m,
            &self.kid,
            &self.out.kem_ciphertext,
        )
    }
    /// The next message on the initiator's session, which only the stored
    /// session opens.
    fn next(&mut self) -> OlmMessage {
        self.out.session.encrypt("second").unwrap()
    }
}

fn refused_as_duplicate(e: &Error) -> bool {
    matches!(
        e,
        Error::Replay | Error::UnknownKemPrekey | Error::UnknownOneTimeKey
    )
}

/// The documented order for one message, in one process holding its lock:
/// prepare, check `is_current`, write with compare-and-swap, commit. On a
/// stale state or a failed compare-and-swap: reload and prepare again.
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
        if !prepared.is_current(&bob.acct, &bob.store) || disk.write_one(&prepared, bob).is_err() {
            pending = prepared.into_pending();
            *bob = disk.load();
            continue;
        }
        return prepared
            .commit(&mut bob.acct, &mut bob.store)
            .map_err(|(e, _)| e);
    }
    panic!("no progress")
}

/// A batch of the given messages against bob's state: the accepted ones
/// folded in, and the refusal of each other one, by index.
fn batch_of(bob: &Dev, msgs: &[&Msg]) -> (PreparedBatch, Vec<(usize, Error)>) {
    let mut batch = PreparedBatch::new(&bob.acct, &bob.store).unwrap();
    let mut refused = Vec::new();
    for (i, msg) in msgs.iter().enumerate() {
        match msg.pending(bob) {
            Ok(p) => {
                if let Err((e, _)) = batch.add(&bob.store, p) {
                    refused.push((i, e));
                }
            }
            Err(e) => refused.push((i, e)),
        }
    }
    (batch, refused)
}

// ---- one message -------------------------------------------------------------------

/// The reviewer's earlier probe, kept: two different first messages A and B
/// are accepted from one state. Following the documented order, each is
/// accepted once, and after a reload neither is accepted again.
#[test]
fn two_exchanges_from_one_state_in_one_process_are_each_accepted_once() {
    for (lr, fb) in COMBINATIONS {
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let b = Msg::new(&mut bob, "C", lr, fb);
        let mut disk = Disk::of(&bob);
        let base = disk.generation;

        // Both read from the same state, before either commits.
        let pa = a.pending(&bob).unwrap();
        let pb = b.prepared(&bob).unwrap();
        assert_eq!(pb.base_generation(), base);

        let ia = accept_following_the_protocol(&mut bob, &mut disk, pa).unwrap();
        assert_eq!(ia.plaintext.as_slice(), a.text().as_bytes());
        assert_eq!(disk.generation, base + 1);

        // B's prepared write is now stale: the check before the write says
        // so, its state can no longer be had, and its compare-and-swap fails.
        assert!(!pb.is_current(&bob.acct, &bob.store), "LR={lr} FB={fb}");
        assert_eq!(
            pb.device_pickle(&bob.acct, &bob.store).unwrap_err(),
            Error::Stale
        );
        assert_eq!(
            pb.device_pickle_without_replay(&bob.acct, &bob.store)
                .unwrap_err(),
            Error::Stale
        );
        let pb = match pb.commit(&mut bob.acct, &mut bob.store) {
            Err((Error::Stale, pb)) => pb,
            other => panic!("LR={lr} FB={fb}: {:?}", other.map(|_| ())),
        };
        let ib = accept_following_the_protocol(&mut bob, &mut disk, pb.into_pending()).unwrap();
        assert_eq!(ib.plaintext.as_slice(), b.text().as_bytes());
        assert_eq!(disk.generation, base + 2);
        assert_eq!(disk.room_keys, [a.text(), b.text()]);

        // Memory is what was written.
        let reloaded = disk.load();
        assert_eq!(
            *pickle_device(&bob.acct, &bob.store).to_json().unwrap(),
            *pickle_device(&reloaded.acct, &reloaded.store)
                .to_json()
                .unwrap()
        );
        let mut reloaded = reloaded;
        for msg in [&a, &b] {
            let e = msg.accept(&mut reloaded).unwrap_err();
            assert!(refused_as_duplicate(&e), "LR={lr} FB={fb}: {e:?}");
        }
        if lr {
            assert_eq!(reloaded.store.replay_record_len(&a.kid), 2);
        }
    }
}

/// The same two exchanges in two processes that loaded one stored state:
/// each process's memory says its exchange is current, so the
/// compare-and-swap on the stored generation refuses the second write.
#[test]
fn two_exchanges_from_one_stored_state_in_two_processes_are_each_accepted_once() {
    for (lr, fb) in COMBINATIONS {
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let b = Msg::new(&mut bob, "C", lr, fb);
        let mut disk = Disk::of(&bob);
        let mut one = disk.load();
        let mut two = disk.load();

        let pa = a.prepared(&one).unwrap();
        let pb = b.prepared(&two).unwrap();
        let pa2 = a.prepared(&two).unwrap();

        disk.write_one(&pa, &one).unwrap();
        pa.commit(&mut one.acct, &mut one.store)
            .map_err(|(e, _)| e)
            .unwrap();

        assert!(pb.is_current(&two.acct, &two.store));
        assert_eq!(disk.write_one(&pb, &two), Err(GenerationMoved));
        assert_eq!(disk.write_one(&pa2, &two), Err(GenerationMoved));
        two = disk.load();
        let ib = {
            let pending = b.pending(&two).unwrap();
            accept_following_the_protocol(&mut two, &mut disk, pending)
        }
        .unwrap();
        assert_eq!(
            ib.plaintext.as_slice(),
            b.text().as_bytes(),
            "LR={lr} FB={fb}"
        );
        let dup = a.pending(&two).unwrap_err();
        assert!(refused_as_duplicate(&dup), "LR={lr} FB={fb}: {dup:?}");
        let (e, _) = pa2
            .into_pending()
            .prepare(&two.acct, &two.store)
            .unwrap_err();
        assert!(refused_as_duplicate(&e), "LR={lr} FB={fb}: {e:?}");
        assert_eq!(disk.sessions.len(), 2, "two sessions, one each");
        assert_eq!(disk.room_keys, [a.text(), b.text()]);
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
        assert_eq!(p.plaintext_for_durable_write().as_slice(), b"room key");

        // The state to persist is step 11's.
        let (acct, store): (vodozemac::olm::Account, PrekeyStore) =
            unpickle_device(p.device_pickle(&bob.acct, &bob.store).unwrap()).unwrap();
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
            *p.prekey_store_pickle_without_replay(&bob.store)
                .unwrap()
                .to_json()
                .unwrap(),
            *store.pickle_without_replay().to_json().unwrap()
        );
        assert_eq!(
            serde_json::to_string(&p.account_pickle(&bob.acct).unwrap()).unwrap(),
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
        assert!(!bob.store.has_unwritten_changes());
    }
}

#[test]
fn a_dropped_exchange_spends_nothing_and_the_message_opens_later() {
    for (lr, fb) in COMBINATIONS {
        let (alice, mut bob) = (Dev::new("@a:x", "A"), Dev::new("@b:y", "B"));
        let (o, m, id) = start(&alice, &mut bob, lr, fb);
        let before = spendable(&bob, &id);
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
        let (batch, _) = {
            let mut b = PreparedBatch::new(&bob.acct, &bob.store).unwrap();
            b.add(
                &bob.store,
                pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap(),
            )
            .unwrap();
            (b, ())
        };
        let shown = format!("{batch:?}");
        assert!(
            !shown.contains("room key"),
            "no plaintext in Debug: {shown}"
        );
        drop(batch);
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
        let (e, _) = second
            .into_pending()
            .prepare(&bob.acct, &bob.store)
            .unwrap_err();
        assert!(refused_as_duplicate(&e), "LR={lr} FB={fb}: {e:?}");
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
    let mut batch = PreparedBatch::new(&other.acct, &other.store).unwrap();
    let (e, p) = batch.add(&other.store, p).unwrap_err();
    assert_eq!(e, Error::Inconsistent("identity key"));
    assert!(batch.entries().is_empty());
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
    let kinds: Vec<(&str, Change)> = vec![
        (
            "account change, reported to nobody",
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
        let mut batch = PreparedBatch::new(&bob.acct, &bob.store).unwrap();
        change(&mut bob);
        assert!(!p.is_current(&bob.acct, &bob.store), "{name}");
        assert!(!batch.is_current(&bob.acct, &bob.store), "{name}");
        if name != "account change, reported to nobody" {
            // The store moved: the batch cannot take more, nor give state.
            let more = pending(&alice, &bob, &m, &id, &o.kem_ciphertext).unwrap();
            assert_eq!(
                batch.add(&bob.store, more).unwrap_err().0,
                Error::Stale,
                "{name}"
            );
            assert_eq!(
                batch.device_pickle(&bob.acct, &bob.store).unwrap_err(),
                Error::Stale
            );
        }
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

// ---- the room key and crashes (decision D-ACCEPT-ATOMIC) -------------------------------

/// Where the process dies.
#[derive(Debug, Clone, Copy)]
enum Crash {
    /// Prepared, nothing written.
    BeforeTheWrite,
    /// The transaction committed; `commit` never ran.
    AfterTheWrite,
    /// `commit` returned; the application may or may not have acted.
    AfterTheCommit,
}

#[test]
fn the_room_key_is_stored_with_the_spent_keys_at_every_crash_point() {
    for (lr, fb) in COMBINATIONS {
        for crash in [
            Crash::BeforeTheWrite,
            Crash::AfterTheWrite,
            Crash::AfterTheCommit,
        ] {
            let what = format!("LR={lr} FB={fb} crash {crash:?}");
            let mut bob = Dev::new("@b:y", "B");
            let mut a = Msg::new(&mut bob, "A", lr, fb);
            let mut disk = Disk::of(&bob);
            let mut one = disk.load();
            let before = spendable(&one, &a.kid);

            let p = a.prepared(&one).unwrap();
            match crash {
                Crash::BeforeTheWrite => {}
                Crash::AfterTheWrite => disk.write_one(&p, &one).unwrap(),
                Crash::AfterTheCommit => {
                    disk.write_one(&p, &one).unwrap();
                    p.commit(&mut one.acct, &mut one.store)
                        .map_err(|(e, _)| e)
                        .unwrap();
                }
            }
            drop(one); // the crash: memory, and any prepared value, are gone

            let mut restored = disk.load();
            match crash {
                Crash::BeforeTheWrite => {
                    // Nothing spent, nothing derived: the message is
                    // accepted again, and its room key stored then.
                    assert_eq!(spendable(&restored, &a.kid), before, "{what}");
                    assert!(disk.room_keys.is_empty(), "{what}");
                    let i = {
                        let pending = a.pending(&restored).unwrap();
                        accept_following_the_protocol(&mut restored, &mut disk, pending)
                    }
                    .unwrap();
                    assert_eq!(i.plaintext.as_slice(), a.text().as_bytes());
                }
                Crash::AfterTheWrite | Crash::AfterTheCommit => {
                    // Keys spent and the session stored, and the room key
                    // with them, in the same transaction: nothing is lost.
                    // The plaintext itself is not recoverable, and need not be.
                    let e = a.pending(&restored).unwrap_err();
                    assert_eq!(
                        e,
                        if lr {
                            Error::Replay
                        } else {
                            Error::UnknownKemPrekey
                        },
                        "{what}"
                    );
                }
            }
            assert_eq!(disk.room_keys, [a.text()], "{what}");
            assert_eq!(disk.sessions.len(), 1, "{what}");
            let (session, record) = &disk.sessions[0];
            assert_eq!((record.kem_last_resort, record.one_time_fallback), (lr, fb));
            let mut session = Session::from_pickle(serde_json::from_str(session).unwrap());
            assert_eq!(session.decrypt(&a.next()).unwrap(), b"second", "{what}");
            // The stored session cannot reopen message 0 (its key is used);
            // that is why the room key goes in with the write.
            assert!(session.decrypt(&OlmMessage::PreKey(a.m.clone())).is_err());
        }
    }
}

/// The write's outcome is unknown (the transaction reported an error, but
/// may have committed). The caller reloads, then decides by the write id:
/// never "drop the value" blindly, never `commit` on the old memory.
#[test]
fn an_unknown_write_outcome_is_settled_by_reloading() {
    for (lr, fb) in COMBINATIONS {
        for landed in [true, false] {
            let what = format!("LR={lr} FB={fb} landed={landed}");
            let mut bob = Dev::new("@b:y", "B");
            let a = Msg::new(&mut bob, "A", lr, fb);
            let mut disk = Disk::of(&bob);
            let one = disk.load();
            let p = a.prepared(&one).unwrap();
            if landed {
                disk.write_one(&p, &one).unwrap();
            }
            // "error: outcome unknown". Reload, then decide.
            let mut reloaded = disk.load();
            match p.recover(&reloaded.store) {
                Ok(i) => {
                    assert!(landed, "{what}");
                    assert_eq!(i.plaintext.as_slice(), a.text().as_bytes());
                }
                Err(pending) => {
                    assert!(!landed, "{what}");
                    let i =
                        accept_following_the_protocol(&mut reloaded, &mut disk, pending).unwrap();
                    assert_eq!(i.plaintext.as_slice(), a.text().as_bytes());
                }
            }
            assert_eq!(disk.room_keys, [a.text()], "{what}: stored exactly once");
        }
    }
}

/// The reviewer's probe: the write landed; memory then moved, so `commit` is
/// stale; before this process reloaded, another correct writer advanced the
/// stored generation. Recovery matches the write id, which other writes
/// keep for the next WRITE_HISTORY writes.
#[test]
fn a_landed_write_is_recognised_after_other_writers_moved_the_generation() {
    for (lr, fb) in COMBINATIONS {
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let mut disk = Disk::of(&bob);
        let mut one = disk.load();
        let p = a.prepared(&one).unwrap();
        disk.write_one(&p, &one).unwrap();
        one.store.generate_one_time_prekey(NOW).unwrap(); // memory moves on
        let (e, p) = p.commit(&mut one.acct, &mut one.store).unwrap_err();
        assert_eq!(e, Error::Stale);
        // Another process: a change, written correctly.
        let mut two = disk.load();
        two.store.generate_one_time_prekey(NOW).unwrap();
        let b = PreparedBatch::new(&two.acct, &two.store).unwrap();
        disk.write_batch(&b, &two).unwrap();
        let reloaded = disk.load();
        assert_eq!(reloaded.store.generation(), p.generation() + 1);
        assert!(reloaded.store.holds_write(&p.write_id()), "LR={lr} FB={fb}");
        let i = p.recover(&reloaded.store).map_err(|_| "not found").unwrap();
        assert_eq!(
            i.plaintext.as_slice(),
            a.text().as_bytes(),
            "LR={lr} FB={fb}"
        );
    }

    // The limit: after WRITE_HISTORY later writes the id is gone. The
    // exchange comes back pending, prepares as a duplicate, and the room key
    // is on disk from the write that landed: nothing stored is lost.
    let mut bob = Dev::new("@b:y", "B");
    let a = Msg::new(&mut bob, "A", true, false);
    let mut disk = Disk::of(&bob);
    let one = disk.load();
    let p = a.prepared(&one).unwrap();
    disk.write_one(&p, &one).unwrap();
    for _ in 0..WRITE_HISTORY {
        let mut two = disk.load();
        two.store.generate_one_time_prekey(NOW).unwrap();
        let b = PreparedBatch::new(&two.acct, &two.store).unwrap();
        disk.write_batch(&b, &two).unwrap();
    }
    let reloaded = disk.load();
    assert!(!reloaded.store.holds_write(&p.write_id()));
    let pending = p.recover(&reloaded.store).unwrap_err();
    let (e, _) = pending
        .prepare(&reloaded.acct, &reloaded.store)
        .unwrap_err();
    assert_eq!(e, Error::Replay);
    assert_eq!(disk.room_keys, [a.text()]);
}

/// README note: `commit` sees memory only, so after a failed write it still
/// releases the plaintext; `recover` on the reloaded state does not.
#[test]
fn the_in_memory_commit_cannot_see_a_failed_write_and_recover_can() {
    let mut bob = Dev::new("@b:y", "B");
    let a = Msg::new(&mut bob, "A", false, false);
    let mut disk = Disk::of(&bob);
    let mut one = disk.load();
    let mut two = disk.load();
    let pa = a.prepared(&one).unwrap();
    let pa2 = a.prepared(&two).unwrap();
    let landed = pa.write_id();
    disk.write_one(&pa, &one).unwrap();
    pa.commit(&mut one.acct, &mut one.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert_eq!(disk.write_one(&pa2, &two), Err(GenerationMoved));
    // The right path: reload, recover. Not this write: the exchange comes
    // back pending and prepares as the duplicate it is.
    let reloaded = disk.load();
    let pa2_again = a.prepared(&two).unwrap();
    assert!(reloaded.store.holds_write(&landed));
    assert!(!reloaded.store.holds_write(&pa2.write_id()));
    let pending = pa2.recover(&reloaded.store).unwrap_err();
    assert!(refused_as_duplicate(
        &pending
            .prepare(&reloaded.acct, &reloaded.store)
            .unwrap_err()
            .0
    ));
    // The misuse: commit on the old memory after a failed write. The commit
    // cannot know; it applies to memory and releases (documented).
    assert!(pa2_again.commit(&mut two.acct, &mut two.store).is_ok());
    assert_eq!(disk.room_keys.len(), 1, "storage is right either way");
}

// ---- several first messages in one write ------------------------------------------------

#[test]
fn a_batch_accepts_several_first_messages_in_one_write() {
    let mut bob = Dev::new("@b:y", "B");
    let msgs: Vec<Msg> = COMBINATIONS
        .iter()
        .enumerate()
        .map(|(i, (lr, fb))| Msg::new(&mut bob, &format!("S{i}"), *lr, *fb))
        .collect();
    let mut more = Msg::new(&mut bob, "T", true, true);
    let mut disk = Disk::of(&bob);
    let mut one = disk.load();
    let base = one.store.generation();
    let all: Vec<&Msg> = msgs.iter().chain([&more]).collect();
    let (batch, refused) = batch_of(&one, &all);
    assert!(refused.is_empty(), "{refused:?}");
    assert_eq!(batch.entries().len(), 5);
    assert_eq!(
        (batch.base_generation(), batch.generation()),
        (base, base + 1)
    );
    // Each entry sees the earlier ones: two exchanges under the same
    // last-resort prekey add two entries, under the same fallback key spend
    // nothing of it.
    let lr_kid = &more.kid;
    let added: Vec<_> = batch
        .entries()
        .iter()
        .filter_map(|e| e.changes().replay_entry.clone())
        .collect();
    assert_eq!(added.len(), 3);
    assert!(added.iter().all(|r| &r.kem_key_id == lr_kid));
    assert!(batch.is_current(&one.acct, &one.store));
    disk.write_batch(&batch, &one).unwrap();
    let inbound = batch
        .commit(&mut one.acct, &mut one.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert_eq!(
        inbound
            .iter()
            .map(|i| String::from_utf8(i.plaintext.to_vec()).unwrap())
            .collect::<Vec<_>>(),
        all.iter().map(|m| m.text()).collect::<Vec<_>>()
    );
    assert_eq!(disk.generation, base + 1, "one write");
    assert_eq!(disk.room_keys.len(), 5);
    let reloaded = disk.load();
    assert_eq!(
        *pickle_device(&reloaded.acct, &reloaded.store)
            .to_json()
            .unwrap(),
        *pickle_device(&one.acct, &one.store).to_json().unwrap(),
        "memory after the commit is what was written"
    );
    assert_eq!(reloaded.store.replay_record_len(lr_kid), 3);
    for m in &all {
        let e = m.pending(&reloaded).unwrap_err();
        assert!(refused_as_duplicate(&e), "{e:?}");
    }
    let mut session = Session::from_pickle(serde_json::from_str(&disk.sessions[4].0).unwrap());
    assert_eq!(session.decrypt(&more.next()).unwrap(), b"second");
}

#[test]
fn two_copies_of_one_message_in_a_batch_give_one_accept_and_one_refusal() {
    for (lr, fb) in COMBINATIONS {
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let mut disk = Disk::of(&bob);
        let mut one = disk.load();
        let (batch, refused) = batch_of(&one, &[&a, &a]);
        assert_eq!(batch.entries().len(), 1, "LR={lr} FB={fb}");
        // The second copy is refused, named as belonging to the session the
        // batch is accepting (it would be `Replay` for LR = 1 and
        // `UnknownKemPrekey` for LR = 0 outside the batch, as below).
        assert_eq!(
            refused,
            [(
                1,
                Error::SessionPendingInBatch {
                    session_id: batch.entries()[0].session_id()
                }
            )],
            "LR={lr} FB={fb}"
        );
        disk.write_batch(&batch, &one).unwrap();
        assert_eq!(
            batch
                .commit(&mut one.acct, &mut one.store)
                .map_err(|(e, _)| e)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(disk.room_keys, [a.text()]);
        if lr {
            assert_eq!(disk.load().store.replay_record_len(&a.kid), 1);
        }
        let e = a.pending(&disk.load()).unwrap_err();
        assert_eq!(
            e,
            if lr {
                Error::Replay
            } else {
                Error::UnknownKemPrekey
            },
            "LR={lr} FB={fb}"
        );
    }
}

#[test]
fn a_refused_message_in_a_batch_spends_nothing_and_does_not_poison_it() {
    for (lr, fb) in COMBINATIONS {
        let what = format!("LR={lr} FB={fb}");
        let mut bob = Dev::new("@b:y", "B");
        let first = Msg::new(&mut bob, "A", lr, fb);
        // The middle message fails its tag (its ciphertext altered).
        let mut bad = Msg::new(&mut bob, "C", false, false);
        bad.out.kem_ciphertext[7] ^= 1;
        let last = Msg::new(&mut bob, "D", lr, fb);
        let mut disk = Disk::of(&bob);
        let mut one = disk.load();
        let bad_spendable = (
            one.acct.find_one_time_key(&bad.m.one_time_key()).is_some(),
            one.store
                .signed_prekey(&one.acct, "@b:y", "B", &bad.kid)
                .is_ok(),
        );
        let (batch, refused) = batch_of(&one, &[&first, &bad, &last]);
        assert_eq!(refused, [(1, Error::FirstMessage)], "{what}");
        assert_eq!(batch.entries().len(), 2, "{what}");
        disk.write_batch(&batch, &one).unwrap();
        batch
            .commit(&mut one.acct, &mut one.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(disk.room_keys, [first.text(), last.text()], "{what}");
        // The refused message's keys are untouched, on disk.
        let restored = disk.load();
        assert_eq!(
            (
                restored
                    .acct
                    .find_one_time_key(&bad.m.one_time_key())
                    .is_some(),
                restored
                    .store
                    .signed_prekey(&restored.acct, "@b:y", "B", &bad.kid)
                    .is_ok()
            ),
            bad_spendable,
            "{what}"
        );
        assert_eq!(bad_spendable, (true, true));
    }

    // A message refused by `add` itself (its one-time key spent by an
    // earlier message of the same batch: a home that handed one key out
    // twice) leaves the batch as it was and spends nothing of its own.
    let mut bob = Dev::new("@b:y", "B");
    let a = Msg::new(&mut bob, "A", false, false);
    let otk = bob
        .sign(serde_json::json!({ "key": a.m.one_time_key().to_base64() }))
        .to_string();
    let carol = Dev::new("@c:x", "C");
    let dev = bob.verified();
    let (kid, obj, _) = bob.kem(false);
    let kem = KemPrekey::from_signed_json(&obj, &kid, &dev).unwrap();
    let otk = CurveOneTimeKey::from_signed_json(&otk, &dev).unwrap();
    let mut out =
        create_outbound(&carol.acct, &carol.user, &carol.device, &dev, &otk, &kem).unwrap();
    let m = first(&mut out, "room key from C");
    let mut disk = Disk::of(&bob);
    let mut one = disk.load();
    let mut batch = PreparedBatch::new(&one.acct, &one.store).unwrap();
    batch.add(&one.store, a.pending(&one).unwrap()).unwrap();
    let second = pending(&carol, &one, &m, &kid, &out.kem_ciphertext).unwrap();
    let (e, _) = batch.add(&one.store, second).unwrap_err();
    assert_eq!(e, Error::UnknownOneTimeKey);
    assert_eq!(batch.entries().len(), 1);
    disk.write_batch(&batch, &one).unwrap();
    batch
        .commit(&mut one.acct, &mut one.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert!(
        disk.load()
            .store
            .signed_prekey(&one.acct, "@b:y", "B", &kid)
            .is_ok(),
        "the refused message's ML-KEM prekey is not spent"
    );
    assert_eq!(disk.room_keys, [a.text()]);
}

#[test]
fn a_batch_beside_a_concurrent_writer_loses_nothing() {
    for (lr, fb) in COMBINATIONS {
        let what = format!("LR={lr} FB={fb}");
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let b = Msg::new(&mut bob, "C", lr, fb);
        let mut disk = Disk::of(&bob);
        let mut one = disk.load();
        let mut two = disk.load();
        // Process one folds A and B; meanwhile process two accepts A and
        // writes new one-time keys with it.
        let (batch, refused) = batch_of(&one, &[&a, &b]);
        assert!(refused.is_empty());
        let new_keys = two.acct.generate_one_time_keys(3).created;
        let ia = {
            let pending = a.pending(&two).unwrap();
            accept_following_the_protocol(&mut two, &mut disk, pending)
        }
        .unwrap();
        assert_eq!(ia.plaintext.as_slice(), a.text().as_bytes());
        // One's write is stale: refused, nothing written.
        assert_eq!(
            disk.write_batch(&batch, &one),
            Err(GenerationMoved),
            "{what}"
        );
        // Retry: reload and fold the same exchanges again.
        one = disk.load();
        let pending = batch.into_pending();
        let mut retry = PreparedBatch::new(&one.acct, &one.store).unwrap();
        let mut refusals = Vec::new();
        for p in pending {
            if let Err((e, _)) = retry.add(&one.store, p) {
                refusals.push(e);
            }
        }
        assert_eq!(refusals.len(), 1, "{what}");
        assert!(
            refused_as_duplicate(&refusals[0]),
            "{what}: {:?}",
            refusals[0]
        );
        disk.write_batch(&retry, &one).unwrap();
        let ib = retry
            .commit(&mut one.acct, &mut one.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(ib.len(), 1);
        assert_eq!(ib[0].plaintext.as_slice(), b.text().as_bytes());
        assert_eq!(disk.room_keys, [a.text(), b.text()], "{what}: each once");
        let stored = disk.load();
        for k in new_keys {
            assert!(
                stored.acct.find_one_time_key(&k).is_some(),
                "{what}: two's keys kept"
            );
        }
    }
}

// ---- account changes in another process (the reviewer's two-process probe) -----------

/// Process two makes one-time keys and "uploads" them; it reports the
/// change to nobody, because nothing asks it to: its write, like every
/// write, stores the next generation. Process one's accept, prepared from
/// the older state, then fails its compare-and-swap instead of writing the
/// older account over the new keys.
#[test]
fn account_changes_from_another_process_survive_an_accept() {
    for (lr, fb) in COMBINATIONS {
        let what = format!("LR={lr} FB={fb}");
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let mut disk = Disk::of(&bob);
        let mut one = disk.load();
        let mut two = disk.load();
        let p = a.prepared(&one).unwrap();

        let uploaded = two.acct.generate_one_time_keys(10).created;
        two.acct.mark_keys_as_published();
        let w = PreparedBatch::new(&two.acct, &two.store).unwrap();
        disk.write_batch(&w, &two).unwrap();
        w.commit(&mut two.acct, &mut two.store).unwrap();

        assert!(
            p.is_current(&one.acct, &one.store),
            "one's memory cannot see it"
        );
        assert_eq!(disk.write_one(&p, &one), Err(GenerationMoved), "{what}");
        one = disk.load();
        let i = accept_following_the_protocol(&mut one, &mut disk, p.into_pending()).unwrap();
        assert_eq!(i.plaintext.as_slice(), a.text().as_bytes());
        let stored = disk.load();
        for k in &uploaded {
            assert!(
                stored.acct.find_one_time_key(k).is_some(),
                "{what}: uploaded keys kept"
            );
        }
        if !fb {
            assert!(
                stored.acct.find_one_time_key(&a.m.one_time_key()).is_none(),
                "{what}: the accept's one-time key is spent"
            );
        }
        let e = a.pending(&stored).unwrap_err();
        assert!(refused_as_duplicate(&e), "{what}: {e:?}");
    }
}

// ---- the rest ---------------------------------------------------------------------------

#[test]
fn a_used_reusable_pair_is_marked_only_for_the_current_pair() {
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
    // The bounded pickle a prepared exchange gives carries only the count
    // and digest of the replay entries; the full pickle grows by exactly one
    // base64'd 32-byte entry per accepted exchange.
    let (carol, mut bob) = (Dev::new("@c:x", "C"), Dev::new("@b:y", "B"));
    let b64 = |n: usize| (32 * n * 4).div_ceil(3);
    let mut id = String::new();
    for n in 1..=4 {
        let (o, m, kid) = start(&carol, &mut bob, true, false);
        id = kid;
        let p = prepared(&carol, &bob, &m, &id, &o.kem_ciphertext).unwrap();
        let entry = p.changes().replay_entry.clone().unwrap();
        assert_eq!(entry.kem_key_id, id);
        let lean = p
            .device_pickle_without_replay(&bob.acct, &bob.store)
            .unwrap()
            .to_json()
            .unwrap();
        let full = p
            .device_pickle(&bob.acct, &bob.store)
            .unwrap()
            .to_json()
            .unwrap();
        // `null` in the lean pickle, a quoted base64 string in the full one.
        assert_eq!(full.len() - lean.len(), b64(n) + 2 - 4, "exchange {n}");
        p.commit(&mut bob.acct, &mut bob.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert!(bob.store.replay_entries().contains(&entry));
    }
    assert_eq!(bob.store.replay_record_len(&id), 4);
}

// ---- the review's follow-up probes ----------------------------------------------------

/// A later pre-key message of a session the batch is accepting (the sender
/// wrote twice before any reply) carries the same session, base key and KEM
/// ciphertext. `add` refuses it, naming the batch's session, and after the
/// commit it opens on that session: the integration's second pass.
#[test]
fn a_later_message_on_a_session_in_the_batch_is_named_and_opens_after_the_commit() {
    for (lr, fb) in COMBINATIONS {
        let what = format!("LR={lr} FB={fb}");
        let mut bob = Dev::new("@b:y", "B");
        let mut a = Msg::new(&mut bob, "A", lr, fb);
        let OlmMessage::PreKey(later) = a.next() else {
            panic!("{what}: not a pre-key message")
        };
        let mut disk = Disk::of(&bob);
        let mut one = disk.load();
        let mut batch = PreparedBatch::new(&one.acct, &one.store).unwrap();
        batch.add(&one.store, a.pending(&one).unwrap()).unwrap();
        let session_id = batch.entries()[0].session_id();
        // Against the state in memory (the batch not yet written), the later
        // message is a valid first message in its own right.
        let p = pending(&a.from, &one, &later, &a.kid, &a.out.kem_ciphertext).unwrap();
        assert_eq!(p.session_id(), session_id, "{what}");
        let (e, _) = batch.add(&one.store, p).unwrap_err();
        assert_eq!(
            e,
            Error::SessionPendingInBatch {
                session_id: session_id.clone()
            },
            "{what}"
        );
        assert_eq!(batch.entries().len(), 1, "{what}");
        disk.write_batch(&batch, &one).unwrap();
        let mut inbound = batch
            .commit(&mut one.acct, &mut one.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(inbound.len(), 1);
        let session = &mut inbound[0].session;
        assert_eq!(session.session_id(), session_id);
        assert_eq!(
            session.decrypt(&OlmMessage::PreKey(later.clone())).unwrap(),
            b"second",
            "{what}"
        );
        assert_eq!(disk.room_keys, [a.text()], "{what}");
        // Outside a batch holding its session, the same message is refused as
        // already accepted, with the ordinary error.
        let e = pending(&a.from, &disk.load(), &later, &a.kid, &a.out.kem_ciphertext).unwrap_err();
        assert!(refused_as_duplicate(&e), "{what}: {e:?}");
    }
}

/// The account changed after the batch was made (keys generated and
/// published): the account pickle and the device pickles are refused, so a
/// caller that skips `is_current` cannot store an account missing them.
#[test]
fn the_account_pickle_of_a_batch_is_refused_after_the_account_changed() {
    for (lr, fb) in COMBINATIONS {
        let what = format!("LR={lr} FB={fb}");
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let mut one = Disk::of(&bob).load();
        let (batch, refused) = batch_of(&one, &[&a]);
        assert!(refused.is_empty(), "{what}");
        assert!(batch.account_pickle(&one.acct).is_ok());
        let made = one.acct.generate_one_time_keys(10).created;
        one.acct.mark_keys_as_published();
        assert!(!batch.is_current(&one.acct, &one.store), "{what}");
        assert!(matches!(batch.account_pickle(&one.acct), Err(Error::Stale)));
        assert_eq!(
            batch.device_pickle(&one.acct, &one.store).unwrap_err(),
            Error::Stale
        );
        assert_eq!(
            batch
                .device_pickle_without_replay(&one.acct, &one.store)
                .unwrap_err(),
            Error::Stale
        );
        // The store did not change, so its pickle alone is still the batch's;
        // it is the account that a write must not take from here.
        assert!(batch.prekey_store_pickle_without_replay(&one.store).is_ok());
        // Made again on the changed account, the write carries the keys.
        let pending = batch.into_pending();
        let mut again = PreparedBatch::new(&one.acct, &one.store).unwrap();
        for p in pending {
            again.add(&one.store, p).map_err(|(e, _)| e).unwrap();
        }
        let written = Account::from_pickle(again.account_pickle(&one.acct).unwrap());
        assert!(
            made.iter().all(|k| written.find_one_time_key(k).is_some()),
            "{what}"
        );
    }
}

/// A write that did not land, then `commit` on a reload of the stored
/// state (instead of `recover`): refused, because a reload is not the
/// memory the batch was made from. Nothing is released.
#[test]
fn a_commit_on_a_reloaded_store_is_refused() {
    for (lr, fb) in COMBINATIONS {
        let what = format!("LR={lr} FB={fb}");
        let mut bob = Dev::new("@b:y", "B");
        let a = Msg::new(&mut bob, "A", lr, fb);
        let mut disk = Disk::of(&bob);
        let one = disk.load();
        let (batch, _) = batch_of(&one, &[&a]);
        // The write is lost (it never reaches the disk).
        let mut reloaded = disk.load();
        assert!(!batch.is_current(&reloaded.acct, &reloaded.store), "{what}");
        let batch = match batch.commit(&mut reloaded.acct, &mut reloaded.store) {
            Err((Error::Stale, b)) => b,
            other => panic!("{what}: {:?}", other.map(|_| ())),
        };
        assert!(disk.room_keys.is_empty());
        // The right path: recover says it did not land; the exchange is
        // accepted from the reload.
        let pending = batch.recover(&reloaded.store).unwrap_err();
        let (again, refused) = {
            let mut b = PreparedBatch::new(&reloaded.acct, &reloaded.store).unwrap();
            let mut refused = Vec::new();
            for p in pending {
                if let Err((e, _)) = b.add(&reloaded.store, p) {
                    refused.push(e);
                }
            }
            (b, refused)
        };
        assert!(refused.is_empty(), "{what}: {refused:?}");
        disk.write_batch(&again, &reloaded).unwrap();
        let inbound = again
            .commit(&mut reloaded.acct, &mut reloaded.store)
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(inbound.len(), 1);
        assert_eq!(disk.room_keys, [a.text()], "{what}");
    }
}

/// Two loads of one stored state look the same (same generation, no change
/// in memory, equal accounts). A batch made on the first is refused on the
/// second at every step, and still good on the first.
#[test]
fn a_batch_is_tied_to_the_memory_it_was_made_from() {
    let mut bob = Dev::new("@b:y", "B");
    let a = Msg::new(&mut bob, "A", true, false);
    let mut disk = Disk::of(&bob);
    let mut m1 = disk.load();
    let mut m2 = disk.load();
    assert_eq!(m1.store.generation(), m2.store.generation());
    let (batch, _) = batch_of(&m1, &[&a]);
    assert!(!batch.is_current(&m2.acct, &m2.store));
    assert_eq!(
        batch.prekey_store_pickle(&m2.store).unwrap_err(),
        Error::Stale
    );
    assert_eq!(
        batch.device_pickle(&m2.acct, &m2.store).unwrap_err(),
        Error::Stale
    );
    let mut b2 = PreparedBatch::new(&m2.acct, &m2.store).unwrap();
    let (e, _) = {
        let mut batch = batch;
        let r = batch.add(&m2.store, a.pending(&m2).unwrap()).unwrap_err();
        // The pending value goes into a batch of m2's own instead.
        b2.add(&m2.store, r.1).map_err(|(e, _)| e).unwrap();
        let batch = match batch.commit(&mut m2.acct, &mut m2.store) {
            Err((Error::Stale, b)) => b,
            other => panic!("{:?}", other.map(|_| ())),
        };
        // On its own memory the batch is current and commits.
        assert!(batch.is_current(&m1.acct, &m1.store));
        disk.write_batch(&batch, &m1).unwrap();
        batch
            .commit(&mut m1.acct, &mut m1.store)
            .map_err(|(e, _)| e)
            .unwrap();
        (r.0, ())
    };
    assert_eq!(e, Error::Stale);
    // m2's batch, prepared from the old state, loses its compare-and-swap.
    assert_eq!(disk.write_batch(&b2, &m2), Err(GenerationMoved));
    assert_eq!(disk.room_keys, [a.text()]);
}

/// Rows left behind for an erased prekey are reported at load and emptied
/// once the write that deletes them is committed.
#[test]
fn rows_to_delete_are_emptied_by_the_write_that_deletes_them() {
    let mut bob = Dev::new("@b:y", "B");
    let a = Msg::new(&mut bob, "A", true, false);
    let mut one = Disk::of(&bob).load();
    a.accept(&mut one).unwrap();
    let rows = one.store.replay_entries();
    assert_eq!(rows.len(), 1);
    // Rotations erase the prekey the row is under; the caller's write
    // leaves the row behind.
    for now in 0..3 {
        one.store.rotate_reusable_keys(&mut one.acct, now).unwrap();
    }
    assert!(!one.store.last_resort_ids().contains(&a.kid));
    let batch = PreparedBatch::new(&one.acct, &one.store).unwrap();
    let lean = batch
        .device_pickle_without_replay(&one.acct, &one.store)
        .unwrap();
    let (acct, store): (_, PrekeyStore) = unpickle_device_with_replay(lean, rows.clone()).unwrap();
    let mut loaded = Dev {
        acct,
        store,
        user: "@b:y".into(),
        device: "B".into(),
    };
    assert_eq!(
        loaded.store.replay_rows_to_delete(),
        std::slice::from_ref(&a.kid)
    );
    let write = PreparedBatch::new(&loaded.acct, &loaded.store).unwrap();
    write
        .commit(&mut loaded.acct, &mut loaded.store)
        .map_err(|(e, _)| e)
        .unwrap();
    assert!(loaded.store.replay_rows_to_delete().is_empty());
}

/// A copy in memory (`copy_beside`) is not a write: it keeps the stored
/// generation and the changes not yet written, a write prepared on it is
/// not current for the original, and of two writes prepared from the
/// original and the copy only one lands.
#[test]
fn a_copy_in_memory_keeps_the_generation_and_only_one_of_two_writes_lands() {
    let mut bob = Dev::new("@b:y", "B");
    let a = Msg::new(&mut bob, "A", true, true);
    let mut disk = Disk::of(&bob);
    let mut one = disk.load();
    one.store.generate_one_time_prekey(NOW).unwrap(); // unwritten
    let acct = Account::from_pickle(one.acct.pickle());
    let store = one.store.copy_beside(&acct).unwrap();
    assert_eq!(store.generation(), one.store.generation());
    assert!(store.has_unwritten_changes());
    assert_eq!(store.len(), one.store.len());
    let copy = Dev {
        acct,
        store,
        user: "@b:y".into(),
        device: "B".into(),
    };
    assert!(Dev::new("@c:y", "C").store.copy_beside(&copy.acct).is_err());

    let mut from_copy = PreparedBatch::new(&copy.acct, &copy.store).unwrap();
    assert!(!from_copy.is_current(&one.acct, &one.store));
    from_copy
        .add(&copy.store, a.pending(&copy).unwrap())
        .map_err(|(e, _)| e)
        .unwrap();
    let from_one = PreparedBatch::new(&one.acct, &one.store).unwrap();
    assert_eq!(from_copy.base_generation(), from_one.base_generation());
    disk.write_batch(&from_copy, &copy).unwrap();
    assert_eq!(disk.write_batch(&from_one, &one), Err(GenerationMoved));
    assert_eq!(disk.room_keys, [a.text()]);
}

/// The stores' compare-and-swap follows the write ids, not the counter
/// alone: a write follows only the stored state it was prepared from, and
/// a state whose counter started again at the same generation (a build
/// that dropped the store, a restore) is not that state.
#[test]
fn a_write_follows_only_the_stored_state_it_was_prepared_from() {
    let bob = Dev::new("@b:y", "B");
    let head = |p: &PrekeyStorePickle| -> PickleHead {
        serde_json::from_str(&p.to_json().unwrap()).unwrap()
    };
    let write = |store: &PrekeyStore| {
        PreparedBatch::new(&bob.acct, store)
            .unwrap()
            .prekey_store_pickle(store)
            .unwrap()
    };
    let w1 = write(&bob.store);
    assert!(w1.follows(None), "the first write, over no prekeys");
    let loaded = PrekeyStorePickle::from_json(&w1.to_json().unwrap()).unwrap();
    let s1 = PrekeyStore::from_pickle(loaded, &bob.acct).unwrap();
    let w2 = write(&s1);
    assert!(w2.follows(Some(&head(&w1))));
    assert_eq!(head(&w2).generation(), 2);
    assert!(!w2.follows(None) && !w1.follows(Some(&head(&w1))));
    // Another state from nothing: the same generations, other write ids.
    let o1 = write(&PrekeyStore::new(&bob.acct));
    assert_eq!(o1.generation(), w1.generation());
    assert!(
        !w2.follows(Some(&head(&o1))),
        "same generation, another state"
    );
}

#[test]
fn a_store_can_be_put_into_the_needs_retirement_state() {
    let mut bob = Dev::new("@b:y", "B");
    assert!(!bob.store.needs_retirement());
    bob.store.require_retirement();
    assert!(bob.store.needs_retirement() && bob.store.has_unwritten_changes());
}
