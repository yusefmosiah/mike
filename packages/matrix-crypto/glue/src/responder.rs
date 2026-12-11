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
use std::collections::BTreeMap;

use ruma::{DeviceId, MilliSecondsSinceUnixEpoch, OwnedUserId, ServerName, UserId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use vodozemac::{
    Curve25519PublicKey,
    olm::{Account, PreKeyMessage, Session},
};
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
/// it. A build without the feature rewrites the account without them (and
/// without what it kept, [`crate::prekeys::Kept`]) but never touches this
/// value: an account loaded without prekeys where it is set lost them for
/// certain, and gets new ones at once, as an account new to the prekeys
/// does. A restore of the whole store restores this value too, so it tells
/// nothing about that case.
pub const PREKEYS_MARK: &str = "x-hybrid-olm.prekeys";

/// The most events kept in the account's pickle ([`Pending`]), and their
/// most bytes (each event as received, plus a first message's plaintext).
/// Every write of the account rewrites them, so they stay small: a first
/// message found while they are full is not accepted (it is held, as for an
/// unknown device, and retried at the next sync, once they were handled),
/// and a later event of the same write is reported undecryptable. One
/// first message can take them past the byte bound by its own size.
pub const KEPT_MAX: (usize, usize) = (32, 512 * 1024);
/// A kept first message older than this is given up (released
/// undecryptable and forgotten) at the first handling attempt that fails,
/// across restarts; a younger one after 3 failed attempts in one process.
pub const KEPT_GIVE_UP_SECS: u64 = 24 * 3600;
/// Handling attempts of a kept first message in one process before it is
/// given up.
pub const KEPT_TRIES: u8 = 3;

/// A to-device event whose handling waits for the write of the sync it
/// arrived in, kept in the account's pickle (`PickledAccount::hybrid_kept`)
/// so that it is stored by that same write: a first message's content
/// (decrypted, its session already stored with it), or a later event of the
/// same sender in that sync (not decrypted yet). Removed by a write of the
/// account after it was handled.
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
    /// When it was kept, in seconds since the epoch.
    #[serde(default)]
    pub since: u64,
}

impl Pending {
    /// An event kept at position `at` of its sync, now.
    pub fn new(at: usize, event: &str, decrypted: Option<Decrypted>) -> Self {
        let since = MilliSecondsSinceUnixEpoch::now().as_secs().into();
        Self {
            at,
            event: event.to_owned(),
            decrypted,
            since,
        }
    }

    /// The event as it arrived.
    pub fn event(&self) -> Option<Box<RawValue>> {
        RawValue::from_string(self.event.clone()).ok()
    }

    /// The mark that a first message's content was handled: the caller's
    /// message hash type (`OlmMessageHash`), saved with what handling it
    /// changed, in the same store save, so that a later attempt (after a
    /// restart, or by another process on the store) releases it without
    /// handling it again. Its own message hash under another sender name.
    pub fn handled_mark<H: DeserializeOwned>(&self) -> Option<H> {
        let mut hash: serde_json::Value =
            serde_json::from_str(&self.decrypted.as_ref()?.message_hash).ok()?;
        let sender = hash.get("sender_key")?.as_str()?;
        hash["sender_key"] = format!("x-hybrid-olm.handled:{sender}").into();
        serde_json::from_value(hash).ok()
    }

    /// A first message's content back, as the caller's types: the
    /// decrypted event, it as raw JSON, the message hash, the encryption
    /// info, the handled mark ([`Pending::handled_mark`]), the sender's key
    /// and the session's id.
    pub fn restore<E, H, I>(&self) -> Option<Restored<E, H, I>>
    where
        E: DeserializeOwned,
        H: DeserializeOwned,
        I: DeserializeOwned,
    {
        let d = self.decrypted.as_ref()?;
        let (event, raw, message_hash, encryption_info) = d.parts()?;
        Some(Restored {
            event,
            raw,
            message_hash,
            encryption_info,
            handled: self.handled_mark()?,
            sender_key: Curve25519PublicKey::from_base64(&d.sender_key).ok()?,
            session_id: d.session_id.clone(),
        })
    }

    fn bytes(&self) -> usize {
        self.event.len() + self.decrypted.as_ref().map_or(0, |d| d.plaintext.len())
    }
}

/// A kept first message's content ([`Pending::restore`]).
#[allow(missing_debug_implementations)]
pub struct Restored<E, H, I> {
    /// The decrypted event.
    pub event: E,
    /// It as raw JSON.
    pub raw: Box<RawValue>,
    /// Its message hash.
    pub message_hash: H,
    /// Its encryption info.
    pub encryption_info: I,
    /// The mark that it was handled.
    pub handled: H,
    /// The sender's key.
    pub sender_key: Curve25519PublicKey,
    /// The session it opened.
    pub session_id: String,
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
    /// Whether the kept events reached [`KEPT_MAX`]: no first message is
    /// accepted until they were handled.
    pub fn kept_full(&self) -> bool {
        let pending = &self.kept.pending;
        let bytes: usize = pending.iter().map(Pending::bytes).sum();
        pending.len() >= KEPT_MAX.0 || bytes >= KEPT_MAX.1
    }

    /// Keeps `pending` in the account until it is handled. A first message's
    /// content is always kept (its session is in the same write); another
    /// event only below [`KEPT_MAX`] (`false`: not kept).
    pub fn keep(&mut self, pending: Pending) -> bool {
        let kept = pending.decrypted.is_some() || !self.kept_full();
        if kept {
            self.kept.pending.push(pending);
        }
        kept
    }

    /// The events waiting to be decrypted, in the order they arrived, taken
    /// out (a sync processes them first, and its write removes them).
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

/// What a pass over a sync carries until its write committed: the first
/// messages it found to hold, the held ones it processes again, how many
/// events came out before the one being processed, and the senders one of
/// whose events it kept (their later events in the sync are kept too, so
/// that each sender's events are handled and returned in the order they
/// arrived). And the caller's `F`: what the pass's start released.
#[derive(Debug)]
pub struct Pass<T, F = ()> {
    /// The first messages to hold ([`Held::settle`]).
    pub holds: Vec<NewHold<T>>,
    /// The held first messages it processes again ([`Held::due`]).
    pub due: Due<T>,
    /// Whether it processes events an earlier write kept undecrypted.
    pub took: bool,
    /// How many events came out before the one being processed.
    pub at: usize,
    /// What its start released.
    pub first: F,
    deferred: Vec<String>,
}

impl<T, F: Default> Default for Pass<T, F> {
    fn default() -> Self {
        Self {
            holds: Vec::new(),
            due: Due::default(),
            took: false,
            at: 0,
            first: F::default(),
            deferred: Vec::new(),
        }
    }
}

fn sender_of(event: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Sender {
        sender: String,
    }
    serde_json::from_str::<Sender>(event).ok().map(|s| s.sender)
}

impl<T, F> Pass<T, F> {
    /// The sender of `event` (JSON) had an event kept in this pass.
    pub fn defer(&mut self, event: &str) {
        if let Some(sender) = sender_of(event)
            && !self.deferred.contains(&sender)
        {
            self.deferred.push(sender);
        }
    }

    /// Whether `event` (JSON) comes after a kept event of its sender, and so
    /// is to be kept too.
    pub fn defers(&self, event: &str) -> bool {
        sender_of(event).is_some_and(|s| self.deferred.contains(&s))
    }

    /// Whether this pass holds a first message from `user`.
    pub fn holds_for(&self, user: &UserId) -> bool {
        self.holds.iter().any(|h| h.user == user)
    }
}

/// How long a held message waits for its sender's device (step 9.1) or for
/// that device to be trusted (section 1), by the wall clock: a clock set back lengthens the wait (within the bounds),
/// one set forward ends it at once.
pub const HOLD_SECS: u64 = 60;
/// The most first messages held for one user, and their most bytes. The
/// unit is the user, not the device: the device's key is the sender's to
/// choose before the device is known. A new device's first burst is a room
/// key for each of its rooms, each a pre-key message of about 3 KB (Olm
/// plus `x.kem`): 256 covers a user in that many encrypted rooms within
/// 1 MiB, which is the real bound. Past either, that user's newest held
/// message goes.
pub const HOLD_PER_USER: (usize, usize) = (256, 1024 * 1024);
/// The most first messages held for the users of one server, and their most
/// bytes: past either, the newest message of that server's user holding
/// the most goes.
pub const HOLD_PER_SERVER: (usize, usize) = (512, 4 * 1024 * 1024);
/// The most first messages held in all, and their most bytes: past either,
/// the newest message of the user holding the most goes, so that no user
/// evicts another's messages while holding more than them.
pub const HOLD_IN_ALL: (usize, usize) = (1024, 8 * 1024 * 1024);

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

/// A machine's hybrid state in memory. First messages whose sender's
/// device the store does not hold yet (step 9.1), and messages from a
/// device the trust rule (section 1) refuses for now, until a device of the
/// sender with the message's key is stored or [`HOLD_SECS`] passed (a
/// message processed again and refused for trust again is held again from
/// its first hold time, [`Held::settle`]): bounded
/// by [`HOLD_PER_USER`], [`HOLD_PER_SERVER`] and [`HOLD_IN_ALL`], past which
/// a message goes (reported undecryptable); changed only when a sync's
/// write committed ([`Held::settle`]), so a pass that is processed again
/// sees the same; dropped by a restart. The kept first messages this
/// process released (never released again by it) and its failed attempts
/// at them. And whether this process has seen its writes refused
/// (`contended`): then each sync first checks for a newer stored account.
#[derive(Debug)]
pub struct Held<T> {
    entries: Vec<Entry<T>>,
    next: u64,
    released: Vec<String>,
    tries: Vec<(String, u8)>,
    /// A write of this process was refused by the generation check.
    pub contended: bool,
}

impl<T> Default for Held<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next: 0,
            released: Vec::new(),
            tries: Vec::new(),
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

    /// Whether a first message from `user` is held: that user's devices
    /// were asked for already, and are not asked for again while it is.
    pub fn holds_for(&self, user: &UserId) -> bool {
        self.entries.iter().any(|e| e.hold.user == user)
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
    /// first held if it was held before. Returns what the bounds drop:
    /// report it undecryptable.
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

    /// Drops messages until every bound holds: each time the newest message
    /// of the user holding the most (by count, or by bytes when a byte
    /// bound is exceeded) among those the exceeded bound covers.
    fn trim(&mut self) -> Vec<T> {
        let mut dropped = Vec::new();
        while let Some(i) = self.victim() {
            dropped.push(self.entries.remove(i).hold.event);
        }
        dropped
    }

    fn victim(&self) -> Option<usize> {
        type Totals<K> = BTreeMap<K, (usize, usize)>;
        let (mut users, mut servers) = (Totals::<&UserId>::new(), Totals::<&ServerName>::new());
        let mut all = (0, 0);
        for e in &self.entries {
            let add = |t: &mut (usize, usize)| *t = (t.0 + 1, t.1 + e.hold.key.len());
            add(users.entry(&e.hold.user).or_default());
            add(servers.entry(e.hold.user.server_name()).or_default());
            add(&mut all);
        }
        // Over a bound: by bytes (`true`) only when not by count.
        let over = |(n, b): (usize, usize), (max_n, max_b): (usize, usize)| {
            (n > max_n || b > max_b).then_some(n <= max_n)
        };
        let user = users
            .iter()
            .find_map(|(u, t)| Some((*u, over(*t, HOLD_PER_USER)?)));
        let server = servers
            .iter()
            .find_map(|(s, t)| Some((*s, over(*t, HOLD_PER_SERVER)?)));
        let (scope, by_bytes): (Box<dyn Fn(&Entry<T>) -> bool>, bool) = match (user, server) {
            (Some((user, by)), _) => (Box::new(move |e| e.hold.user == user), by),
            (None, Some((server, by))) => {
                (Box::new(move |e| e.hold.user.server_name() == server), by)
            }
            (None, None) => (Box::new(|_| true), over(all, HOLD_IN_ALL)?),
        };
        let weight = |e: &Entry<T>| {
            let (n, b) = users[&*e.hold.user];
            if by_bytes { b } else { n }
        };
        let candidates = self.entries.iter().enumerate().filter(|(_, e)| scope(e));
        candidates
            .max_by_key(|(_, e)| (weight(e), e.since, e.id))
            .map(|(i, _)| i)
    }
}

impl<T> Held<T> {
    /// Of the kept first messages `all` (the stored account's), those this
    /// process has not released yet; forgets what it noted of any no longer
    /// kept.
    pub fn to_release(&mut self, all: &[Pending]) -> Vec<Pending> {
        let kept = |event: &String| all.iter().any(|p| p.event == *event);
        self.released.retain(kept);
        self.tries.retain(|(event, _)| kept(event));
        let fresh = all.iter().filter(|p| !self.released.contains(&p.event));
        fresh.cloned().collect()
    }

    /// Of `all`, those this process released and that are still kept: to
    /// forget.
    pub fn unforgotten(&self, all: &[Pending]) -> Vec<Pending> {
        let done = all.iter().filter(|p| self.released.contains(&p.event));
        done.cloned().collect()
    }

    /// An attempt at handling `pending` ended at `now`, successfully or not
    /// (`ok`): whether to release it, as handled or else as undecryptable.
    /// A failed one is given up (released) after [`KEPT_TRIES`] failed
    /// attempts in this process, or at once once older than
    /// [`KEPT_GIVE_UP_SECS`]. A released one is never released again by this
    /// process.
    pub fn attempted(&mut self, pending: &Pending, ok: bool, now: u64) -> bool {
        let at = self.tries.iter().position(|(e, _)| *e == pending.event);
        let tries = at.map_or(0, |at| self.tries[at].1) + 1;
        let old = now.saturating_sub(pending.since) > KEPT_GIVE_UP_SECS;
        if ok || tries >= KEPT_TRIES || old {
            self.tries.retain(|(event, _)| *event != pending.event);
            self.released.push(pending.event.clone());
            return true;
        }
        match at {
            Some(at) => self.tries[at].1 = tries,
            None => self.tries.push((pending.event.clone(), tries)),
        }
        false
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
        assert!(held.holds_for(user_id!("@a:x")) && !held.holds_for(user_id!("@b:x")));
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

    fn holds(user: &str, n: usize, bytes: usize) -> Vec<NewHold<String>> {
        let name = user.trim_start_matches('@');
        (0..n)
            .map(|i| hold(user, &format!("{name}/{i:04}"), bytes))
            .collect()
    }

    fn held_by(dropped: &[String], user: &str) -> usize {
        let name = format!("{}/", user.trim_start_matches('@'));
        dropped.iter().filter(|d| d.starts_with(&name)).count()
    }

    #[test]
    fn a_user_holds_a_new_devices_burst_and_past_the_bounds_loses_its_newest() {
        // A burst of room keys from a new device: all held.
        let mut held = Held::default();
        let burst = holds("@a:x", HOLD_PER_USER.0, 3 * 1024);
        assert!(held.settle(&Due::default(), burst, 0).is_empty());
        // Past the count: that user's newest go, not its oldest.
        let dropped = held.settle(&Due::default(), holds("@a:y", 1, 1), 1);
        assert!(dropped.is_empty(), "another user, another server");
        let more = vec![hold("@a:x", "a:x/late", 1)];
        assert_eq!(held.settle(&Due::default(), more, 2), ["a:x/late"]);
        // Past the bytes: the user's newest too.
        let mut held = Held::default();
        let half = HOLD_PER_USER.1 / 2 + 1;
        held.settle(&Due::default(), vec![hold("@a:x", "first", half)], 0);
        let dropped = held.settle(&Due::default(), vec![hold("@a:x", "second", half)], 1);
        assert_eq!(dropped, ["second"]);
        // The same event held twice is one entry.
        let mut held = Held::default();
        let twice = vec![hold("@a:x", "a", 1), hold("@a:x", "a", 1)];
        held.settle(&Due::default(), twice, 0);
        assert_eq!(held.due(1, &ready("@a:x")).retry.len(), 1);
    }

    #[test]
    fn past_a_shared_bound_the_user_holding_the_most_loses_its_newest() {
        // One server: its users share its bound, and the one holding the
        // most pays, whoever came last.
        let mut held = Held::default();
        let (n, _) = HOLD_PER_SERVER;
        held.settle(&Due::default(), holds("@big:s", 200, 1), 0);
        held.settle(&Due::default(), holds("@mid:s", 150, 1), 1);
        let dropped = held.settle(&Due::default(), holds("@new:s", n - 350 + 10, 1), 2);
        assert_eq!(dropped.len(), 10);
        assert_eq!(held_by(&dropped, "@big:s"), 10, "{dropped:?}");
        assert!(
            dropped.contains(&"big:s/0199".to_owned()),
            "its newest first"
        );
        // In all: many servers; a flooding user cannot push the others out
        // while it holds more than they do, and then all share the loss.
        let mut held = Held::default();
        let (n, _) = HOLD_IN_ALL;
        for s in 0..9 {
            held.settle(&Due::default(), holds(&format!("@u:s{s}"), 100, 1), 0);
        }
        let flood = holds("@flood:f", HOLD_PER_USER.0, 1);
        let dropped = held.settle(&Due::default(), flood, 1);
        let over = 900 + HOLD_PER_USER.0 - n;
        assert_eq!(dropped.len(), over);
        assert_eq!(held_by(&dropped, "@flood:f"), over);
        // Then the loss is shared: every user keeps as many, give or take one.
        let more = (0..9).flat_map(|s| holds(&format!("@v:s{s}"), 100, 1));
        assert_eq!(held.settle(&Due::default(), more.collect(), 2).len(), 900);
        let mut kept = BTreeMap::<&UserId, usize>::new();
        for e in &held.entries {
            *kept.entry(&e.hold.user).or_default() += 1;
        }
        let (min, max) = (kept.values().min(), kept.values().max());
        assert_eq!((kept.len(), min, max), (19, Some(&53), Some(&54)));
        // By bytes: the user holding the most bytes, not the most messages.
        let mut held = Held::default();
        let big = HOLD_PER_USER.1 - 2048;
        for u in 0..4 {
            held.settle(&Due::default(), holds(&format!("@few{u}:b"), 1, big), 0);
        }
        let dropped = held.settle(&Due::default(), holds("@many:b", 100, 1024), 1);
        assert_eq!(dropped, ["few3:b/0000"]);
    }

    fn content(plaintext: &str) -> Decrypted {
        let hash = json!({"sender_key": "k", "hash": "h"});
        Decrypted::new(plaintext, ("k".into(), "s".into()), &hash, &7)
    }

    #[test]
    fn pending_contents_and_events_are_kept_apart_and_forgotten_by_event() {
        let account = Account::new();
        let mut prekeys = Prekeys::new(&mut Account::from_pickle(account.pickle()), now());
        let raw = |s: &str| format!(r#"{{"e":"{s}"}}"#);
        let c = Some(content(r#"{"type":"m.dummy"}"#));
        assert!(prekeys.keep(Pending::new(0, &raw("a"), c)));
        assert!(prekeys.keep(Pending::new(1, &raw("b"), None)));
        assert!(prekeys.has_pending_events());
        let contents = prekeys.pending_contents();
        assert_eq!(contents.len(), 1);
        let d = contents[0].decrypted.as_ref().unwrap();
        let (e, r, h, i): (serde_json::Value, _, serde_json::Value, u8) = d.parts().unwrap();
        assert_eq!(
            (e["type"].as_str(), h["hash"].as_str(), i),
            (Some("m.dummy"), Some("h"), 7)
        );
        assert_eq!(r.get(), d.plaintext);
        assert_eq!(prekeys.take_pending_events().len(), 1);
        assert!(!prekeys.has_pending_events());
        assert_eq!(prekeys.pending_contents().len(), 1);
        prekeys.forget_pending(&contents);
        assert!(prekeys.pending_contents().is_empty());
    }

    #[test]
    fn a_kept_content_restores_with_its_handled_mark() {
        type R = Restored<serde_json::Value, serde_json::Value, u8>;
        let key = Account::new().curve25519_key().to_base64();
        let mut d = content(r#"{"type":"m.dummy"}"#);
        d.sender_key = key.clone();
        let p = Pending::new(3, "{}", Some(d));
        let r: R = p.restore().unwrap();
        assert_eq!(r.message_hash, json!({"sender_key": "k", "hash": "h"}));
        assert_eq!(
            r.handled,
            json!({"sender_key": "x-hybrid-olm.handled:k", "hash": "h"})
        );
        assert!(p.since > 0 && r.session_id == "s" && r.encryption_info == 7);
        assert_eq!(
            (r.sender_key.to_base64(), r.event["type"].as_str()),
            (key, Some("m.dummy"))
        );
        // Not restored: no content, or a sender key that is not one.
        assert!(
            Pending::new(0, "{}", None)
                .restore::<(), (), ()>()
                .is_none()
        );
        let p = Pending::new(0, "{}", Some(content("{}")));
        assert!(
            p.restore::<serde_json::Value, serde_json::Value, u8>()
                .is_none()
        );
        assert!(p.handled_mark::<serde_json::Value>().is_some());
    }

    #[test]
    fn the_kept_events_are_bounded_and_a_content_is_never_refused() {
        let account = Account::new();
        let mut prekeys = Prekeys::new(&mut Account::from_pickle(account.pickle()), now());
        for i in 0..KEPT_MAX.0 - 1 {
            assert!(prekeys.keep(Pending::new(i, &format!("{i}"), None)));
        }
        assert!(!prekeys.kept_full());
        assert!(prekeys.keep(Pending::new(0, "last", None)));
        assert!(prekeys.kept_full());
        assert!(!prekeys.keep(Pending::new(0, "refused", None)));
        assert!(prekeys.keep(Pending::new(0, "content", Some(content("{}")))));
        // By bytes too.
        let mut prekeys = Prekeys::new(&mut Account::from_pickle(account.pickle()), now());
        let big = "x".repeat(KEPT_MAX.1);
        assert!(prekeys.keep(Pending::new(0, &big, None)));
        assert!(prekeys.kept_full() && !prekeys.keep(Pending::new(0, "1", None)));
    }

    #[test]
    fn a_senders_later_events_are_deferred_once_one_was_kept() {
        let mut pass: Pass<String> = Pass::default();
        let from = |s: &str| json!({"sender": s, "type": "m.room.encrypted"}).to_string();
        assert!(!pass.defers(&from("@a:x")));
        pass.defer(&from("@a:x"));
        pass.defer(&from("@a:x"));
        assert!(pass.defers(&from("@a:x")) && !pass.defers(&from("@b:x")));
        assert!(!pass.defers("not json"));
        assert!(!pass.holds_for(user_id!("@a:x")));
        pass.holds.push(hold("@a:x", "a", 1));
        assert!(pass.holds_for(user_id!("@a:x")));
    }

    #[test]
    fn a_kept_message_is_released_once_per_process_and_given_up_after_its_tries() {
        let mut held: Held<String> = Held::default();
        let (a, b) = (Pending::new(0, "a", None), Pending::new(1, "b", None));
        let all = [a.clone(), b.clone()];
        let ids = |p: Vec<Pending>| p.into_iter().map(|p| p.event).collect::<Vec<_>>();
        assert_eq!(ids(held.to_release(&all)), ["a", "b"]);
        assert!(held.attempted(&a, true, a.since));
        // Released, its forget refused: never released again, forgotten.
        assert_eq!(ids(held.to_release(&all)), ["b"]);
        assert_eq!(ids(held.unforgotten(&all)), ["a"]);
        for _ in 1..KEPT_TRIES {
            assert!(!held.attempted(&b, false, b.since));
        }
        assert!(held.attempted(&b, false, b.since), "given up");
        assert!(held.to_release(&all).is_empty());
        // Once forgotten, nothing remains noted.
        assert!(held.to_release(&[]).is_empty() && held.unforgotten(&all).is_empty());
        // An old one is given up at its first failure, across restarts.
        let mut held: Held<String> = Held::default();
        assert!(held.attempted(&a, false, a.since + KEPT_GIVE_UP_SECS + 1));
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
