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
    Error, PrekeyStorePickle, PreparedBatch, SessionRecord, VerifiedDevice, event::KemFields,
};
use ruma::{DeviceId, UserId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vodozemac::olm::{Account, PreKeyMessage, Session};
use zeroize::Zeroizing;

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

/// The generation an account was stored at, read from its stored pickle
/// without loading it: the member `hybrid_prekeys.generation` of
/// matrix-sdk-crypto's `PickledAccount` (absent: an account stored without
/// prekeys, generation 0).
#[derive(Debug, Default, Deserialize)]
pub struct StoredGeneration {
    #[serde(default)]
    hybrid_prekeys: Option<GenerationOnly>,
}

#[derive(Debug, Deserialize)]
struct GenerationOnly {
    generation: u64,
}

/// A write of the account that did not find the generation it was prepared
/// from: another writer (process, tab, copy) stored the account since.
/// Nothing of the transaction it was in is written.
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
        write!(
            f,
            "the stored account is at generation {}, and this write of it was prepared for {}: \
             another writer stored it since",
            self.stored,
            self.written
                .map_or("an account without prekeys".into(), |w| w
                    .saturating_sub(1)
                    .to_string()),
        )
    }
}

impl std::error::Error for GenerationMismatch {}

/// The compare-and-swap of every write of an account, run inside the store
/// transaction that writes it, before anything is written: the write stores
/// the generation one more than the stored one (`stored`: what is stored now,
/// `None` if no account is; `written`: the prekeys of the pickle to write).
/// An account stored without prekeys is at generation 0. A pickle without
/// prekeys (no write could be prepared) is written only over an account that
/// has none either. Where no account is stored there is nothing to
/// overwrite: any write goes (a new account, or one brought in from
/// elsewhere), and of two racing first writes the second finds the first's.
pub fn check_generation(
    stored: Option<&StoredGeneration>,
    written: Option<&PrekeyStorePickle>,
) -> Result<(), GenerationMismatch> {
    let Some(stored) = stored else {
        return Ok(());
    };
    let stored = stored.hybrid_prekeys.as_ref().map_or(0, |g| g.generation);
    let written = written.map(PrekeyStorePickle::generation);
    let expected = match written {
        Some(w) => stored.checked_add(1) == Some(w),
        None => stored == 0,
    };
    expected
        .then_some(())
        .ok_or(GenerationMismatch { stored, written })
}

/// How long a first message waits for its sender's device (step 9.1).
pub const HOLD_SECS: u64 = 60;

/// First messages whose sender's device the store does not hold yet (step
/// 9.1), by a key naming the event, until the device is known or
/// [`HOLD_SECS`] passed. In memory only: a restart drops them (redelivery
/// does not bring them back; they stay undecryptable).
#[derive(Debug)]
pub struct Held<T> {
    entries: BTreeMap<String, (u64, T, bool)>,
}

impl<T> Default for Held<T> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}

impl<T: Clone> Held<T> {
    /// Holds `event` from `now`, or keeps holding it from when it was first
    /// held.
    pub fn hold(&mut self, key: String, event: T, now: u64) {
        self.entries.entry(key).or_insert((now, event, false)).2 = false;
    }

    /// At the start of a sync: the events to process again now, and the ones
    /// whose time ran out, taken out.
    pub fn due(&mut self, now: u64) -> (Vec<T>, Vec<T>) {
        let mut expired = Vec::new();
        self.entries.retain(|_, (since, event, again)| {
            *again = now.saturating_sub(*since) <= HOLD_SECS;
            if !*again {
                expired.push(event.clone());
            }
            *again
        });
        (
            self.entries.values().map(|(_, e, _)| e.clone()).collect(),
            expired,
        )
    }

    /// Once the sync's write committed: drops what it processed again and
    /// did not hold again.
    pub fn settle(&mut self) {
        self.entries.retain(|_, (_, _, again)| !*again);
    }
}

/// Puts each of `later` (released after the write committed) back where it
/// arrived among `events`: `at` holds, for each, how many events came out
/// before it. What `later` holds beyond `at` goes last.
pub fn release_in_order<T>(events: &mut Vec<T>, at: Vec<usize>, later: Vec<T>) {
    let mut later = later.into_iter();
    for (n, (pos, event)) in at.into_iter().zip(later.by_ref()).enumerate() {
        events.insert(pos.saturating_add(n).min(events.len()), event);
    }
    events.extend(later);
}

#[cfg(test)]
mod tests {
    use pqolm::{PrekeyStore, sign_object};
    use ruma::{device_id, user_id};
    use serde_json::json;

    use super::*;

    fn stored(json: &str) -> StoredGeneration {
        serde_json::from_str(json).unwrap()
    }

    /// The prekeys of a write storing generation `g`.
    fn written(g: u64) -> PrekeyStorePickle {
        let account = Account::new();
        let store: PrekeyStore = PrekeyStore::new(&account);
        let batch = PreparedBatch::new(&account, &store).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(
            &batch
                .prekey_store_pickle(&store)
                .unwrap()
                .to_json()
                .unwrap(),
        )
        .unwrap();
        v["generation"] = g.into();
        PrekeyStorePickle::from_json(&v.to_string()).unwrap()
    }

    #[test]
    fn a_write_stores_the_generation_after_the_stored_one() {
        let at = |g: u64| {
            stored(&format!(
                r#"{{"pickle":{{}},"hybrid_prekeys":{{"generation":{g}}}}}"#
            ))
        };
        let without = stored(r#"{"pickle":{}}"#);
        // Nothing stored: any write goes.
        for w in [Some(written(1)), Some(written(7)), None] {
            assert!(check_generation(None, w.as_ref()).is_ok());
        }
        // Stored without prekeys: generation 0.
        assert!(check_generation(Some(&without), Some(&written(1))).is_ok());
        assert!(check_generation(Some(&without), None).is_ok());
        assert!(check_generation(Some(&without), Some(&written(2))).is_err());
        // Stored at 3: only 4.
        assert!(check_generation(Some(&at(3)), Some(&written(4))).is_ok());
        for w in [3, 5, 1] {
            let e = check_generation(Some(&at(3)), Some(&written(w))).unwrap_err();
            assert_eq!(
                e,
                GenerationMismatch {
                    stored: 3,
                    written: Some(w)
                }
            );
        }
        assert!(
            check_generation(Some(&at(3)), None).is_err(),
            "prekeys dropped"
        );
        assert!(check_generation(Some(&at(u64::MAX)), Some(&written(0))).is_err());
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

    #[test]
    fn a_held_message_is_retried_until_its_time_runs_out() {
        let mut held = Held::default();
        held.hold("a".into(), 'a', 100);
        assert_eq!(held.due(130), (vec!['a'], vec![]));
        held.hold("a".into(), 'a', 130); // held again: still from 100
        held.settle();
        assert_eq!(held.due(100 + HOLD_SECS), (vec!['a'], vec![]));
        held.settle(); // processed, not held again: gone
        assert_eq!(held.due(100 + HOLD_SECS), (vec![], vec![]));
        held.hold("b".into(), 'b', 0);
        assert_eq!(held.due(HOLD_SECS + 1), (vec![], vec!['b']));
        assert_eq!(held.due(HOLD_SECS + 1), (vec![], vec![]));
    }

    #[test]
    fn released_events_go_back_where_they_arrived() {
        let mut events = vec!['a', 'c', 'e'];
        release_in_order(&mut events, vec![1, 2, 3], vec!['b', 'd', 'f', 'g']);
        assert_eq!(events, ['a', 'b', 'c', 'd', 'e', 'f', 'g']);
        let mut events = vec!['x'];
        release_in_order(&mut events, vec![0, usize::MAX], vec!['w', 'y']);
        assert_eq!(events, ['w', 'x', 'y']);
    }
}
