//! The responder's side (section 9 of the session set-up's specification):
//! which stored device sent a first message, the first message folded into
//! the write of the sync it arrived in, and the compare-and-swap every store
//! runs inside the transaction that writes an account.
//!
//! The write is `pqolm`'s [`PreparedBatch`], held by the account's
//! [`Prekeys`] from the first accepted message of a sync until the sync's
//! one store transaction: every pickle of the account in that transaction
//! comes from it, with each accepted exchange's step 11 applied, and so does
//! the copy the caller's cache is reloaded from once it committed.

use pqolm::{
    Error, PickleHead, PrekeyStorePickle, PreparedBatch, SessionRecord, VerifiedDevice,
    event::KemFields,
};
use ruma::{DeviceId, OwnedUserId, UserId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use vodozemac::olm::{Account, PreKeyMessage, Session};
use zeroize::{Zeroize, Zeroizing};

use crate::Prekeys;

/// A first message accepted into the sync's write: its session (after the
/// first message), the session's record, and the plaintext, for the write's
/// own transaction only until it committed.
pub struct Accepted {
    /// The new session, having decrypted the first message.
    pub session: Session,
    /// The record to store with it.
    pub record: SessionRecord,
    /// The first message's plaintext. Only state written in the same
    /// transaction as the write may be derived from it before that
    /// transaction committed; nothing may be released or acted on.
    pub plaintext: Zeroizing<Vec<u8>>,
}

impl Prekeys {
    /// Steps 9.2 to 9.11 for a first message from `initiator` (the device
    /// store's object, checked by [`initiator_device`]): accepted, it is
    /// folded into this sync's write ([`Prekeys::write_id`]), changing
    /// nothing in memory: the keys it spends are spent only in what that
    /// write stores. Every refusal spends nothing.
    /// [`Error::SessionPendingInBatch`] names a later message of a session
    /// this write accepts: decrypt it on that session once the write
    /// committed.
    pub fn accept(
        &mut self,
        account: &Account,
        (own_user, own_device): (&UserId, &DeviceId),
        initiator: &VerifiedDevice,
        message: &PreKeyMessage,
        kem: &KemFields,
    ) -> Result<Accepted, Error> {
        let pending = pqolm::create_inbound(
            account,
            own_user.as_str(),
            own_device.as_str(),
            &self.store,
            initiator,
            message,
            &kem.key_id,
            &kem.ciphertext,
        )?;
        let write = match self.write.take() {
            Some(write) if write.is_current(account, &self.store) => write,
            // A write holding accepts no longer matches memory: nothing may
            // be added to it (it is refused when saved, and redelivery
            // brings its messages back).
            Some(write) if !write.entries().is_empty() => {
                self.write = Some(write);
                return Err(Error::Stale);
            }
            _ => PreparedBatch::new(account, &self.store)?,
        };
        let write = self.write.insert(write);
        let entry = write.add(&self.store, pending).map_err(|(e, _)| e)?;
        Ok(Accepted {
            session: Session::from_pickle(entry.session_pickle()),
            record: entry.record().clone(),
            plaintext: entry.plaintext_for_durable_write(),
        })
    }

    /// Whether this sync's write holds an accepted first message. While it
    /// does, nothing else may change the account (a classical pre-key
    /// message is held until the write committed).
    pub fn holds_accepts(&self) -> bool {
        self.write.as_ref().is_some_and(|w| !w.entries().is_empty())
    }

    /// The sessions this sync's write accepted, each as it is after its first
    /// message, with its record: stored in the same transaction.
    pub fn accepted_sessions(&self) -> Vec<(Session, SessionRecord)> {
        let entries = self.write.as_ref().map(PreparedBatch::entries);
        let entries = entries.unwrap_or_default().iter();
        entries
            .map(|e| (Session::from_pickle(e.session_pickle()), e.record().clone()))
            .collect()
    }

    /// The id of the write prepared for the next save: after a save whose
    /// outcome is unknown, a reload of the stored state says whether it
    /// landed ([`pqolm::PrekeyStore::holds_write`]).
    pub fn write_id(&self) -> Option<pqolm::WriteId> {
        self.write.as_ref().map(PreparedBatch::write_id)
    }
}

/// Step 9.1: of the devices of the sender whose Curve25519 key is the
/// event's `sender_key` (as the device store holds them: user id, device id
/// and signed device keys), the one that passes section 6's steps 1 to 4.
/// `None` if there is none (hold the message and fetch the user's devices),
/// an error if there are several or it does not pass.
pub fn initiator_device<'a, K: Serialize + 'a>(
    sender: &UserId,
    matching: impl IntoIterator<Item = (&'a DeviceId, &'a K)>,
) -> Result<Option<VerifiedDevice>, Error> {
    let mut matching = matching.into_iter();
    let Some((device_id, keys)) = matching.next() else {
        return Ok(None);
    };
    if matching.next().is_some() {
        return Err(Error::Malformed("several devices with the sender's key"));
    }
    let json = serde_json::to_string(keys).map_err(|_| Error::Malformed("device keys"))?;
    VerifiedDevice::from_signed_json(&json, sender.as_str(), device_id.as_str()).map(Some)
}

/// The head of an account's stored prekeys, read from its stored pickle
/// without loading it: the member `hybrid_prekeys` of matrix-sdk-crypto's
/// `PickledAccount`, its generation and last write ids only (absent: an
/// account stored without prekeys, generation 0).
#[derive(Debug, Default, Deserialize)]
pub struct StoredGeneration {
    #[serde(default)]
    hybrid_prekeys: Option<PickleHead>,
}

/// A write of the account that does not follow the stored state: another
/// writer (process, tab, copy, a build without the feature) stored the
/// account since this one was loaded. Nothing of the transaction it was in
/// is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationMismatch {
    /// The stored generation.
    pub stored: u64,
    /// The generation the write would have stored (`None`: an account
    /// pickled without its prekeys).
    pub written: Option<u64>,
}

impl std::fmt::Display for GenerationMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let written = self
            .written
            .map_or("without prekeys".into(), |w| format!("at {w}"));
        write!(
            f,
            "the stored account is at generation {}, and this write of it ({written}) was not \
             prepared from it: another writer stored it since",
            self.stored,
        )
    }
}

impl std::error::Error for GenerationMismatch {}

/// The compare-and-swap of every write of an account, run inside the store
/// transaction that writes it, before anything is written (`stored`: what
/// is stored now, `None` if no account is; `written`: the prekeys of the
/// pickle to write). The write must follow the stored state
/// ([`PrekeyStorePickle::follows`]): the next generation, prepared from the
/// state whose last write is stored, so a write from a state whose counter
/// started again (ABA) is refused too. An account stored without prekeys is
/// at generation 0 with no writes. A pickle without prekeys (no write could
/// be prepared) is written only over an account that has none either. Where
/// no account is stored there is nothing to overwrite: any write goes (a new
/// account, or one brought in from elsewhere).
pub fn check_generation(
    stored: Option<&StoredGeneration>,
    written: Option<&PrekeyStorePickle>,
) -> Result<(), GenerationMismatch> {
    let Some(stored) = stored else {
        return Ok(());
    };
    let head = stored.hybrid_prekeys.as_ref();
    let follows = match written {
        Some(w) => w.follows(head),
        None => head.is_none(),
    };
    follows.then_some(()).ok_or(GenerationMismatch {
        stored: head.map_or(0, PickleHead::generation),
        written: written.map(PrekeyStorePickle::generation),
    })
}

/// The custom value a store keeps once an account with prekeys was saved in
/// it. A build without the feature rewrites the account without them but
/// never touches this value: an account loaded without prekeys where it is
/// set was rewritten so, and is treated as restored (its prekeys need
/// retiring). A restore of the whole store restores this value too, so it
/// tells nothing about that case.
pub const PREKEYS_MARK: &str = "x-hybrid-olm.prekeys";

/// A to-device event whose handling waits for the write of the sync it
/// arrived in, kept in the account's pickle (`PickledAccount::hybrid_kept`)
/// so that it is stored by that same write: a first message's content
/// (decrypted, its session already stored with it) or a later message of a
/// session that write accepts (not decrypted yet). Removed by the write
/// after the one that handled it; a crash or a refused write in between
/// handles it again (at least once, never lost).
#[derive(Clone, Serialize, Deserialize)]
pub struct Pending {
    /// How many events of its sync came out before it.
    pub at: usize,
    /// The event as it arrived (encrypted), as JSON text (the account is
    /// pickled as MessagePack too, which keeps no raw JSON).
    pub event: String,
    /// What it decrypted to, for a first message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decrypted: Option<Decrypted>,
}

impl Pending {
    /// The event as it arrived.
    pub fn event(&self) -> Option<Box<RawValue>> {
        RawValue::from_string(self.event.clone()).ok()
    }
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending")
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

/// A first message's decrypted content, with what its release needs. The
/// plaintext is erased when this is dropped.
#[derive(Clone, Serialize, Deserialize)]
pub struct Decrypted {
    /// The decrypted event's JSON.
    pub plaintext: String,
    /// The sender's Curve25519 key, base64.
    pub sender_key: String,
    /// The session it opened.
    pub session_id: String,
    /// matrix-sdk-crypto's `OlmMessageHash` of it, as JSON text.
    pub message_hash: String,
    /// matrix-sdk-crypto's `EncryptionInfo` of it, as JSON text.
    pub encryption_info: String,
}

impl Drop for Decrypted {
    fn drop(&mut self) {
        self.plaintext.zeroize();
    }
}

impl Decrypted {
    /// A first message's content: its decrypted event `plaintext` (JSON),
    /// what it came from, and the caller's message hash and encryption info.
    pub fn new(
        plaintext: &str,
        (sender_key, session_id): (String, String),
        message_hash: &impl Serialize,
        encryption_info: &impl Serialize,
    ) -> Self {
        Self {
            plaintext: plaintext.to_owned(),
            sender_key,
            session_id,
            message_hash: serde_json::to_string(message_hash).unwrap_or_default(),
            encryption_info: serde_json::to_string(encryption_info).unwrap_or_default(),
        }
    }

    /// The parts back: the decrypted event, it as raw JSON, the message
    /// hash and the encryption info, as the caller's types.
    pub fn parts<E, H, I>(&self) -> Option<(E, Box<RawValue>, H, I)>
    where
        E: DeserializeOwned,
        H: DeserializeOwned,
        I: DeserializeOwned,
    {
        Some((
            serde_json::from_str(&self.plaintext).ok()?,
            RawValue::from_string(self.plaintext.clone()).ok()?,
            serde_json::from_str(&self.message_hash).ok()?,
            serde_json::from_str(&self.encryption_info).ok()?,
        ))
    }
}

impl Prekeys {
    /// Keeps `pending` in the account until it is handled.
    pub fn hold_pending(&mut self, pending: Pending) {
        self.kept.pending.push(pending);
    }

    /// The events waiting to be decrypted, taken out (a sync processes them
    /// first, and its write removes them).
    pub fn take_pending_events(&mut self) -> Vec<Box<RawValue>> {
        let (events, rest) = std::mem::take(&mut self.kept.pending)
            .into_iter()
            .partition(|p| p.decrypted.is_none());
        self.kept.pending = rest;
        events.iter().filter_map(Pending::event).collect()
    }

    /// The first messages' contents waiting to be handled.
    pub fn pending_contents(&self) -> Vec<Pending> {
        let pending = self.kept.pending.iter().filter(|p| p.decrypted.is_some());
        pending.cloned().collect()
    }

    /// Forgets the contents that were handled.
    pub fn forget_pending(&mut self, handled: &[Pending]) {
        self.kept
            .pending
            .retain(|p| !handled.iter().any(|h| h.event == p.event));
    }

    /// Whether events wait to be decrypted.
    pub fn has_pending_events(&self) -> bool {
        self.kept.pending.iter().any(|p| p.decrypted.is_none())
    }
}

/// How long a first message waits for its sender's device (step 9.1).
pub const HOLD_SECS: u64 = 60;
/// The most first messages held for one sender, and their most bytes.
pub const HOLD_PER_SENDER: (usize, usize) = (8, 256 * 1024);
/// The most first messages held in all, and their most bytes.
pub const HOLD_IN_ALL: (usize, usize) = (64, 2 * 1024 * 1024);

/// A first message to hold, found during a sync's pass: held once that
/// pass's write committed ([`Held::settle`]).
#[derive(Debug, Clone)]
pub struct NewHold<T> {
    /// The sender.
    pub user: OwnedUserId,
    /// The sender's Curve25519 key, base64.
    pub sender_key: String,
    /// The event's JSON: one entry per distinct event.
    pub key: String,
    /// The event.
    pub event: T,
}

#[derive(Debug)]
struct Entry<T> {
    id: u64,
    since: u64,
    hold: NewHold<T>,
}

/// First messages whose sender's device the store does not hold yet (step
/// 9.1), until a device of the sender with the message's key is stored or
/// [`HOLD_SECS`] passed. Bounded: [`HOLD_PER_SENDER`] and [`HOLD_IN_ALL`];
/// past either, the oldest goes (reported undecryptable). In memory only: a
/// restart drops them. Changes only when a sync's write committed
/// ([`Held::settle`]), so a pass that is processed again sees the same.
/// Also whether this process has seen its writes refused (`contended`):
/// then each sync first checks for a newer stored account.
#[derive(Debug)]
pub struct Held<T> {
    entries: Vec<Entry<T>>,
    next: u64,
    /// A write of this process was refused by the generation check.
    pub contended: bool,
}

impl<T> Default for Held<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next: 0,
            contended: false,
        }
    }
}

/// What a sync processes again ([`Held::due`]).
#[derive(Debug)]
pub struct Due<T> {
    /// The events whose sender's device is now stored.
    pub retry: Vec<T>,
    /// The events whose time ran out: undecryptable.
    pub expired: Vec<T>,
    ids: Vec<u64>,
}

impl<T> Default for Due<T> {
    fn default() -> Self {
        Self {
            retry: Vec::new(),
            expired: Vec::new(),
            ids: Vec::new(),
        }
    }
}

impl<T: Clone> Held<T> {
    /// The senders and keys waited for, each once.
    pub fn waiting(&self) -> Vec<(OwnedUserId, String)> {
        let mut waiting: Vec<_> = self
            .entries
            .iter()
            .map(|e| (e.hold.user.clone(), e.hold.sender_key.clone()))
            .collect();
        waiting.sort();
        waiting.dedup();
        waiting
    }

    /// Whether a first message from `user`'s device with `sender_key` is
    /// held: that user's devices were asked for already.
    pub fn holds_for(&self, user: &UserId, sender_key: &str) -> bool {
        let mut holds = self.entries.iter().map(|e| &e.hold);
        holds.any(|h| h.user == user && h.sender_key == sender_key)
    }

    /// At the start of a sync: the events whose sender and key are now in
    /// `ready` (a stored device of the sender has that key), and those whose
    /// time ran out. Nothing is removed until [`Held::settle`].
    pub fn due(&self, now: u64, ready: &[(OwnedUserId, String)]) -> Due<T> {
        let mut due = Due::default();
        for e in &self.entries {
            let expired = now.saturating_sub(e.since) > HOLD_SECS;
            let sender = (e.hold.user.clone(), e.hold.sender_key.clone());
            if expired {
                due.expired.push(e.hold.event.clone());
            } else if ready.contains(&sender) {
                due.retry.push(e.hold.event.clone());
            } else {
                continue;
            }
            due.ids.push(e.id);
        }
        due
    }

    /// Once the sync's write committed: what it processed again (`due`)
    /// goes, and what it found to hold (`holds`) is held, from when it was
    /// first held if it was held before. Returns what the bounds drop, the
    /// oldest first: report it undecryptable.
    pub fn settle(&mut self, due: &Due<T>, holds: Vec<NewHold<T>>, now: u64) -> Vec<T> {
        let mut gone = Vec::new();
        self.entries.retain(|e| {
            let keep = !due.ids.contains(&e.id);
            if !keep {
                gone.push((e.hold.key.clone(), e.since));
            }
            keep
        });
        for hold in holds {
            if self.entries.iter().any(|e| e.hold.key == hold.key) {
                continue;
            }
            let since = gone
                .iter()
                .find(|(k, _)| *k == hold.key)
                .map_or(now, |g| g.1);
            self.next += 1;
            let entry = Entry {
                id: self.next,
                since,
                hold,
            };
            self.entries.push(entry);
        }
        self.entries.sort_by_key(|e| e.since);
        self.trim()
    }

    fn trim(&mut self) -> Vec<T> {
        let bytes = |e: &Entry<T>| e.hold.key.len();
        let mut dropped = Vec::new();
        loop {
            let over_sender = self.entries.iter().position(|e| {
                let same = self.entries.iter().filter(|o| o.hold.user == e.hold.user);
                let (n, b) = same.fold((0, 0), |(n, b), o| (n + 1, b + bytes(o)));
                n > HOLD_PER_SENDER.0 || b > HOLD_PER_SENDER.1
            });
            let total: usize = self.entries.iter().map(bytes).sum();
            let over_all = self.entries.len() > HOLD_IN_ALL.0 || total > HOLD_IN_ALL.1;
            match (over_sender, over_all) {
                (Some(i), _) => dropped.push(self.entries.remove(i).hold.event),
                (None, true) => dropped.push(self.entries.remove(0).hold.event),
                (None, false) => return dropped,
            }
        }
    }
}

/// Puts each of `later` (released after the write committed) back where it
/// arrived among `events`: each with how many events came out before it.
pub fn release_in_order<T>(events: &mut Vec<T>, later: Vec<(usize, T)>) {
    for (n, (pos, event)) in later.into_iter().enumerate() {
        events.insert(pos.saturating_add(n).min(events.len()), event);
    }
}

#[cfg(test)]
mod tests {
    use pqolm::{PrekeyStore, sign_object};
    use ruma::{device_id, user_id};
    use serde_json::json;

    use super::*;

    /// The stored head of an account pickle holding `prekeys`.
    fn stored(prekeys: Option<&PrekeyStorePickle>) -> StoredGeneration {
        let member = prekeys.map(|p| p.to_json().unwrap().to_string());
        let json = match member {
            Some(p) => format!(r#"{{"pickle":{{}},"hybrid_prekeys":{p}}}"#),
            None => r#"{"pickle":{}}"#.to_owned(),
        };
        serde_json::from_str(&json).unwrap()
    }

    /// The prekeys a write of `store` stores, and the store loaded from them.
    fn write(account: &Account, store: &PrekeyStore) -> (PrekeyStorePickle, PrekeyStore) {
        let batch = PreparedBatch::new(account, store).unwrap();
        let json = batch.prekey_store_pickle(store).unwrap().to_json().unwrap();
        let pickle = || PrekeyStorePickle::from_json(&json).unwrap();
        (
            pickle(),
            PrekeyStore::from_pickle(pickle(), account).unwrap(),
        )
    }

    #[test]
    fn a_write_must_follow_the_stored_state() {
        let account = Account::new();
        let (w1, s1) = write(&account, &PrekeyStore::new(&account));
        let (w2, s2) = write(&account, &s1);
        let (w3, _) = write(&account, &s2);
        // Nothing stored: any write goes.
        for w in [Some(&w1), Some(&w3), None] {
            assert!(check_generation(None, w).is_ok());
        }
        // Stored without prekeys: only a first write, or none.
        assert!(check_generation(Some(&stored(None)), Some(&w1)).is_ok());
        assert!(check_generation(Some(&stored(None)), None).is_ok());
        assert!(check_generation(Some(&stored(None)), Some(&w2)).is_err());
        // Stored at 2: only the write prepared from it.
        assert!(check_generation(Some(&stored(Some(&w2))), Some(&w3)).is_ok());
        for w in [&w1, &w2] {
            assert!(check_generation(Some(&stored(Some(&w2))), Some(w)).is_err());
        }
        let e = check_generation(Some(&stored(Some(&w2))), None).unwrap_err();
        assert_eq!(
            e,
            GenerationMismatch {
                stored: 2,
                written: None
            },
            "prekeys dropped"
        );
        // A state whose counter started again: the same generation, not the
        // same state (ABA).
        let (o1, t1) = write(&account, &PrekeyStore::new(&account));
        let (o2, _) = write(&account, &t1);
        assert_eq!(o2.generation(), w2.generation());
        assert!(check_generation(Some(&stored(Some(&o2))), Some(&w3)).is_err());
        assert!(check_generation(Some(&stored(Some(&o1))), Some(&w2)).is_err());
    }

    fn device(account: &Account, device: &str) -> serde_json::Value {
        let user = "@alice:example.org";
        let object = json!({
            "user_id": user,
            "device_id": device,
            "algorithms": [pqolm::ALGORITHM],
            "keys": {
                format!("curve25519:{device}"): account.curve25519_key().to_base64(),
                format!("ed25519:{device}"): account.ed25519_key().to_base64(),
            },
        });
        sign_object(account, user, device, object).unwrap()
    }

    #[test]
    fn the_sender_is_the_one_stored_device_with_its_key() {
        let alice = user_id!("@alice:example.org");
        let (one, two) = (Account::new(), Account::new());
        let (a, b) = (device_id!("A"), device_id!("B"));
        let (ka, kb) = (device(&one, "A"), device(&two, "B"));
        assert!(
            initiator_device::<serde_json::Value>(alice, [])
                .unwrap()
                .is_none()
        );
        let found = initiator_device(alice, [(a, &ka)]).unwrap().unwrap();
        assert_eq!(found.curve25519(), one.curve25519_key());
        assert!(matches!(
            initiator_device(alice, [(a, &ka), (b, &kb)]),
            Err(Error::Malformed(_))
        ));
        // Its object must pass section 6: here, under another device id.
        assert!(initiator_device(alice, [(b, &ka)]).is_err());
    }

    fn hold(user: &str, key: &str, bytes: usize) -> NewHold<String> {
        NewHold {
            user: UserId::parse(user).unwrap(),
            sender_key: format!("key of {user}"),
            key: format!("{key}{}", "x".repeat(bytes.saturating_sub(key.len()))),
            event: key.to_owned(),
        }
    }

    fn ready(user: &str) -> Vec<(OwnedUserId, String)> {
        vec![(UserId::parse(user).unwrap(), format!("key of {user}"))]
    }

    #[test]
    fn a_held_message_is_retried_once_its_device_is_known_until_its_time_runs_out() {
        let mut held = Held::default();
        held.settle(&Due::default(), vec![hold("@a:x", "a", 1)], 100);
        assert!(held.holds_for(user_id!("@a:x"), "key of @a:x"));
        assert!(
            !held.holds_for(user_id!("@a:x"), "other") && !held.holds_for(user_id!("@b:x"), "")
        );
        assert_eq!(held.waiting(), ready("@a:x"));
        // Not retried while no device with its key is stored.
        let due = held.due(130, &[]);
        assert!(due.retry.is_empty() && due.expired.is_empty());
        let due = held.due(130, &ready("@a:x"));
        assert_eq!(due.retry, ["a"]);
        // Held again by the pass that retried it: still from 100.
        held.settle(&due, vec![hold("@a:x", "a", 1)], 130);
        assert_eq!(held.due(100 + HOLD_SECS, &ready("@a:x")).retry, ["a"]);
        let due = held.due(101 + HOLD_SECS, &[]);
        assert_eq!(due.expired, ["a"]);
        // Processed and not held again: gone.
        held.settle(&due, vec![], 101 + HOLD_SECS);
        assert!(held.waiting().is_empty());
    }

    #[test]
    fn nothing_changes_until_the_pass_that_saw_it_committed() {
        let mut held = Held::default();
        held.settle(&Due::default(), vec![hold("@a:x", "a", 1)], 0);
        // A pass sees it expired, and its write is refused: the next pass
        // sees it again, so its report is not lost.
        assert_eq!(held.due(HOLD_SECS + 1, &[]).expired, ["a"]);
        let due = held.due(HOLD_SECS + 1, &[]);
        assert_eq!(due.expired, ["a"]);
        held.settle(&due, vec![], HOLD_SECS + 1);
        assert!(held.due(HOLD_SECS + 1, &[]).expired.is_empty());
    }

    #[test]
    fn the_bounds_drop_the_oldest_and_report_it() {
        let mut held = Held::default();
        let (n, bytes) = HOLD_PER_SENDER;
        let one: Vec<_> = (0..n + 2)
            .map(|i| hold("@a:x", &format!("a{i:02}"), 1))
            .collect();
        let dropped = held.settle(&Due::default(), one, 0);
        assert_eq!(dropped, ["a00", "a01"], "per sender, by count");
        let others = (0..HOLD_IN_ALL.0).map(|i| hold(&format!("@u{i}:x"), &format!("u{i}"), 1));
        let dropped = held.settle(&Due::default(), others.collect(), 2);
        assert_eq!(dropped.len(), n, "in all, by count: the oldest go first");
        assert!(dropped.iter().all(|d| d.starts_with('a')));
        let mut held = Held::default();
        let half = bytes / 2 + 1;
        held.settle(&Due::default(), vec![hold("@a:x", "a", half)], 0);
        let dropped = held.settle(&Due::default(), vec![hold("@a:x", "b", half)], 1);
        assert_eq!(dropped, ["a"], "per sender, by bytes: the oldest goes");
        let mut held = Held::default();
        let big = (0..9).map(|i| hold(&format!("@v{i}:x"), &format!("v{i}"), HOLD_PER_SENDER.1));
        assert_eq!(
            held.settle(&Due::default(), big.collect(), 0).len(),
            1,
            "in all, by bytes"
        );
        // The same event held twice is one entry.
        let mut held = Held::default();
        held.settle(
            &Due::default(),
            vec![hold("@a:x", "a", 1), hold("@a:x", "a", 1)],
            0,
        );
        assert_eq!(held.due(1, &ready("@a:x")).retry.len(), 1);
    }

    #[test]
    fn pending_contents_and_events_are_kept_apart_and_forgotten_by_event() {
        let account = Account::new();
        let mut prekeys = Prekeys::new(&mut Account::from_pickle(account.pickle()), now());
        let raw = |s: &str| format!(r#"{{"e":"{s}"}}"#);
        let content = Decrypted {
            plaintext: r#"{"type":"m.dummy"}"#.into(),
            sender_key: String::new(),
            session_id: String::new(),
            message_hash: r#"{"h": 1}"#.into(),
            encryption_info: "7".into(),
        };
        prekeys.hold_pending(Pending {
            at: 0,
            event: raw("a"),
            decrypted: Some(content),
        });
        prekeys.hold_pending(Pending {
            at: 1,
            event: raw("b"),
            decrypted: None,
        });
        assert!(prekeys.has_pending_events());
        let contents = prekeys.pending_contents();
        assert_eq!(contents.len(), 1);
        let d = contents[0].decrypted.as_ref().unwrap();
        let (e, r, h, i): (serde_json::Value, _, serde_json::Value, u8) = d.parts().unwrap();
        assert_eq!(
            (e["type"].as_str(), h["h"].as_u64(), i),
            (Some("m.dummy"), Some(1), 7)
        );
        assert_eq!(r.get(), d.plaintext);
        assert_eq!(prekeys.take_pending_events().len(), 1);
        assert!(!prekeys.has_pending_events());
        assert_eq!(prekeys.pending_contents().len(), 1);
        prekeys.forget_pending(&contents);
        assert!(prekeys.pending_contents().is_empty());
    }

    fn now() -> ruma::MilliSecondsSinceUnixEpoch {
        ruma::MilliSecondsSinceUnixEpoch(ruma::uint!(0))
    }

    #[test]
    fn released_events_go_back_where_they_arrived() {
        let mut events = vec!['a', 'c', 'e'];
        release_in_order(&mut events, vec![(1, 'b'), (2, 'd'), (3, 'f'), (3, 'g')]);
        assert_eq!(events, ['a', 'b', 'c', 'd', 'e', 'f', 'g']);
        let mut events = vec!['x'];
        release_in_order(&mut events, vec![(0, 'w'), (usize::MAX, 'y')]);
        assert_eq!(events, ['w', 'x', 'y']);
    }
}
