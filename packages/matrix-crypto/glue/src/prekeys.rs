//! The ML-KEM prekeys' side of an Olm account: upload, counts, rotation,
//! retirement and the prepared write, through `pqolm`'s prekey store. An
//! account of matrix-sdk-crypto holds one [`Prekeys`] and hands it its
//! `vodozemac` account.

use std::collections::BTreeMap;

use pqolm::{Error, PrekeyStore, PrekeyStorePickle, PreparedBatch, maintenance};
use ruma::{
    DeviceId, MilliSecondsSinceUnixEpoch, OneTimeKeyAlgorithm, OwnedOneTimeKeyId, UInt, UserId,
    serde::Raw, uint,
};
use serde_json::value::RawValue;
use tracing::{debug, warn};
use vodozemac::olm::{Account, AccountPickle};

use crate::Keys;

/// What the upkeep could not do or holds back, in memory only.
#[derive(Clone, Debug, Default)]
struct Upkeep {
    last_error: Option<Error>,
    /// Reports in a row that found keys waiting for upload.
    waiting_reports: u64,
    /// A rotation due at the last report and held back by the wait.
    held_back: Option<pqolm::RotationReason>,
    /// The store was made when this value was loaded (an upstream-format
    /// pickle): its keys exist only in memory until it is saved.
    adopted: bool,
}

/// What the account's pickle keeps for this crate beside the prekey store
/// (`PickledAccount::hybrid_kept`).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Kept {
    /// Events whose handling waits for a write ([`crate::responder::Pending`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<crate::responder::Pending>,
    /// The stored prekeys went back ([`Prekeys::require_retirement`]), until
    /// retired: the prekey store does not keep that state itself (it derives
    /// it from the account at load).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restored: bool,
}

impl Kept {
    /// Nothing kept: the member is left out of the pickle.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && !self.restored
    }
}

/// An account's prekey store, the write prepared for its next save, and what
/// its upkeep could not do.
#[derive(Debug)]
pub struct Prekeys {
    pub(crate) store: PrekeyStore,
    pub(crate) write: Option<PreparedBatch>,
    upkeep: Upkeep,
    /// What the account's pickle keeps for this crate.
    pub kept: Kept,
}

fn secs(now: MilliSecondsSinceUnixEpoch) -> u64 {
    now.as_secs().into()
}

impl Prekeys {
    /// The prekeys of a new account, or of one that lived without them: what
    /// its next upload carries. If they cannot be made (the system's
    /// randomness failed), an empty store, and the error for
    /// [`Prekeys::health`]; upkeep makes the pair later.
    pub fn new(account: &mut Account, now: MilliSecondsSinceUnixEpoch) -> Self {
        let (store, last_error) = match maintenance::new_device(account, secs(now)) {
            Ok(store) => (store, None),
            Err(error) => {
                warn!(%error, "Hybrid prekeys not made");
                (PrekeyStore::new(account), Some(error))
            }
        };
        Self {
            store,
            write: None,
            upkeep: Upkeep {
                last_error,
                ..Default::default()
            },
            kept: Kept::default(),
        }
    }

    /// The prekeys saved with `account`, checked against it. An account saved
    /// without them (an upstream-format pickle) gets new ones, as a new
    /// account does, with its fallback key kept through the grace period
    /// beside the new pair; the caller saves them before anything is
    /// uploaded ([`Prekeys::adopted`]), so that every later load finds the
    /// same keys. `kept` is what was saved with them ([`Kept`]).
    pub fn load(
        account: &mut Account,
        pickle: Option<PrekeyStorePickle>,
        kept: Kept,
        now: MilliSecondsSinceUnixEpoch,
    ) -> Result<Self, Error> {
        let Some(pickle) = pickle else {
            let mut prekeys = Self::new(account, now);
            prekeys.upkeep.adopted = true;
            prekeys.kept = kept;
            return Ok(prekeys);
        };
        let store = PrekeyStore::from_pickle(pickle, account)?;
        let last_error = store.needs_retirement().then_some(Error::NeedsRetirement);
        let mut prekeys = Self {
            store,
            write: None,
            upkeep: Upkeep {
                last_error,
                ..Default::default()
            },
            kept,
        };
        if prekeys.kept.restored {
            prekeys.require_retirement();
        }
        Ok(prekeys)
    }

    /// The prekey store.
    pub fn store(&self) -> &PrekeyStore {
        &self.store
    }

    /// Whether the store was made when this value was loaded and has not been
    /// saved since.
    pub fn adopted(&self) -> bool {
        self.upkeep.adopted
    }

    /// A copy in memory beside `account`, a copy of this value's account:
    /// not a write ([`PrekeyStore::copy_beside`]); the copy stores the same
    /// generation and its own write. A write this value prepared is not
    /// copied: a copy never carries another's accepted first messages.
    pub fn copy_beside(&self, account: &Account) -> Result<Self, Error> {
        Ok(Self {
            store: self.store.copy_beside(account)?,
            write: None,
            upkeep: self.upkeep.clone(),
            kept: self.kept.clone(),
        })
    }

    /// Puts the prekeys into the needs-retirement state: the stored account
    /// went back (see [`crate::responder::PREKEYS_MARK`]).
    pub fn require_retirement(&mut self) {
        self.store.require_retirement();
        self.upkeep.last_error = Some(Error::NeedsRetirement);
        self.kept.restored = true;
    }

    /// Takes over what `other`'s upkeep could not do: for a copy of an
    /// account made through its pickle.
    pub fn copy_upkeep(&mut self, other: &Prekeys) {
        self.upkeep.clone_from(&other.upkeep);
    }

    /// Whether any key is made and not yet published, so that an upload may
    /// be in flight and nothing new may be made.
    pub fn waiting_for_upload(&self, account: &Account) -> bool {
        maintenance::waiting_for_upload(&self.store, account)
    }

    /// Takes the key counts a homeserver reported, at `now`: tops up the
    /// ML-KEM one-time prekeys (a count the homeserver omits is zero if
    /// `is_missing_count_zero`, or if it gave the Curve25519 count:
    /// homeservers leave out an algorithm with no keys), marks the reusable
    /// pair used when either of its kinds is no longer unused, and rotates or
    /// erases it as it falls due; nothing is made while any key waits for
    /// upload. An error is kept for [`Prekeys::health`]; nothing rotates while
    /// the store needs retiring.
    pub fn receive_key_counts(
        &mut self,
        account: &mut Account,
        counts: &BTreeMap<OneTimeKeyAlgorithm, UInt>,
        unused_fallback_keys: Option<&[OneTimeKeyAlgorithm]>,
        is_missing_count_zero: bool,
        now: MilliSecondsSinceUnixEpoch,
    ) {
        let count = counts.get(&pqolm::KEM_KEY_ALGORITHM.into()).copied();
        let zero =
            is_missing_count_zero || counts.contains_key(&OneTimeKeyAlgorithm::SignedCurve25519);
        let count = count.or(zero.then_some(uint!(0))).map(u64::from);
        let unused: Option<Vec<&str>> =
            unused_fallback_keys.map(|keys| keys.iter().map(|k| k.as_str()).collect());
        let waiting = maintenance::waiting_for_upload(&self.store, account);
        let upkeep = &mut self.upkeep;
        upkeep.waiting_reports = if waiting {
            upkeep.waiting_reports.saturating_add(1)
        } else {
            0
        };
        match maintenance::on_report(
            &mut self.store,
            account,
            count,
            unused.as_deref(),
            secs(now),
        ) {
            Ok(done) => {
                debug!(?done, "Hybrid prekeys maintained");
                (upkeep.last_error, upkeep.held_back) = (None, done.waiting_for_upload);
            }
            Err(error) => {
                warn!(%error, "Hybrid prekeys not maintained");
                upkeep.last_error = Some(error);
            }
        }
    }

    /// Retires both reusable keys at once, with no grace, and makes a new pair
    /// to upload: for a device restored from a copy of its store, or one that
    /// cannot rule that out. Refused while keys wait for upload
    /// ([`Error::WaitingForUpload`]): upload them first.
    pub fn retire(
        &mut self,
        account: &mut Account,
        now: MilliSecondsSinceUnixEpoch,
    ) -> Result<(), Error> {
        maintenance::retire(&mut self.store, account, secs(now))?;
        self.upkeep.last_error = None;
        self.kept.restored = false;
        Ok(())
    }

    /// Marks every prekey published, after an upload succeeded.
    pub fn mark_published(&mut self) {
        if let Err(error) = self.store.mark_published() {
            self.upkeep.last_error = Some(error);
        }
    }

    /// The generations of the write prepared for the next save: the stored
    /// generation the save must find, and the one it stores.
    pub fn pending_write(&self) -> Option<(u64, u64)> {
        self.write
            .as_ref()
            .map(|w| (w.base_generation(), w.generation()))
    }

    /// Prepares the write of `account` and the prekeys for the next save;
    /// every pickle comes from it until either changes. A write that still
    /// matches memory is kept, with the first messages it accepted; one that
    /// accepted any and no longer matches is refused ([`Error::Stale`]):
    /// nothing may be written for it.
    pub fn prepare_write(&mut self, account: &Account) -> Result<(), Error> {
        match &self.write {
            Some(write) if write.is_current(account, &self.store) => Ok(()),
            Some(write) if !write.entries().is_empty() => Err(Error::Stale),
            _ => {
                self.write = Some(PreparedBatch::new(account, &self.store)?);
                Ok(())
            }
        }
    }

    /// The pickles of the write prepared for the next save, or of one
    /// prepared now. If none can be prepared (the store's counter is spent, or
    /// the system's randomness failed; [`Prekeys::health`] names which), the
    /// account alone: it then loads as an account that lived without
    /// prekeys, and every prekey it held is refused as unknown (fail closed,
    /// at a cost to availability only).
    pub fn pickles(&self, account: &Account) -> (AccountPickle, Option<PrekeyStorePickle>) {
        let fresh;
        let write = match &self.write {
            Some(write) if write.is_current(account, &self.store) => Some(write),
            _ => {
                fresh = PreparedBatch::new(account, &self.store).ok();
                fresh.as_ref()
            }
        };
        let pickles = write.and_then(|write| {
            Some((
                write.account_pickle(account).ok()?,
                write.prekey_store_pickle(&self.store).ok()?,
            ))
        });
        match pickles {
            Some((account, store)) => (account, Some(store)),
            None => {
                warn!("Account pickled without its hybrid prekeys: no write could be prepared");
                (account.pickle(), None)
            }
        }
    }

    fn upload_objects(
        &self,
        account: &Account,
        user_id: &UserId,
        device_id: &DeviceId,
    ) -> Result<maintenance::UploadObjects, Error> {
        maintenance::upload_objects(&self.store, account, user_id.as_str(), device_id.as_str())
    }

    /// The upload's one-time and fallback keys with the prekeys not yet
    /// published added, or the error that keeps them out (then nothing is
    /// to be uploaded).
    pub fn keys_for_upload(
        &self,
        account: &Account,
        user_id: &UserId,
        device_id: &DeviceId,
        (mut one_time_keys, mut fallback_keys): (Keys, Keys),
    ) -> Result<(Keys, Keys), Error> {
        let objects = self
            .upload_objects(account, user_id, device_id)
            .inspect_err(|error| {
                warn!(%error, "Nothing uploaded: the hybrid prekeys cannot be");
            })?;
        for (objects, keys) in [
            (objects.one_time_keys, &mut one_time_keys),
            (objects.fallback_keys, &mut fallback_keys),
        ] {
            for (name, object) in objects {
                let id = OwnedOneTimeKeyId::try_from(name)
                    .map_err(|_| Error::Malformed("prekey name"))?;
                let raw = RawValue::from_string(object.to_string())
                    .map_err(|_| Error::Malformed("prekey object"))?;
                keys.insert(id, Raw::from_json(raw));
            }
        }
        Ok((one_time_keys, fallback_keys))
    }

    /// The prekeys' state: whether they need retiring, whether keys wait for
    /// upload (and for how many reports in a row, with any rotation that wait
    /// holds back), and what the last upkeep, save or upload could not do.
    pub fn health(
        &self,
        account: &Account,
        user_id: &UserId,
        device_id: &DeviceId,
    ) -> maintenance::Health {
        let last_error = (self.upkeep.last_error.clone())
            .or_else(|| self.upload_objects(account, user_id, device_id).err())
            .or_else(|| PreparedBatch::new(account, &self.store).err());
        maintenance::Health {
            waiting_reports: self.upkeep.waiting_reports,
            rotation_held_back: self.upkeep.held_back,
            ..maintenance::health(&self.store, account, last_error)
        }
    }
}

/// A key upload response's counts, with the hybrid one-time count 0 if the
/// homeserver left it out (a kind it leaves out has none).
pub fn counts_after_upload(
    counts: &BTreeMap<OneTimeKeyAlgorithm, UInt>,
) -> BTreeMap<OneTimeKeyAlgorithm, UInt> {
    let mut counts = counts.clone();
    counts
        .entry(pqolm::KEM_KEY_ALGORITHM.into())
        .or_insert(uint!(0));
    counts
}
