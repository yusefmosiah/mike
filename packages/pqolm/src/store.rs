//! The responder's ML-KEM prekeys (sections 3, 11 and 13): the seeds, the
//! replay records of the last-resort prekeys, publication state, the
//! rotation of the reusable keys, and the pickle that persists all of it.
//!
//! The Curve25519 fallback keys are the account's. This store does not keep
//! a second list of them: whether a key is a fallback key, and which is the
//! current and which the previous one, is read from the vodozemac account
//! itself ([`fallback_keys`]). The store only notes, beside each last-resort
//! prekey, the fallback key made with it, so that a fallback key generated or
//! forgotten behind the store's back is noticed
//! ([`PrekeyStore::needs_retirement`]).
//!
//! Every change to the store increments its [`PrekeyStore::generation`], a
//! counter kept in the pickle: the value a caller compares-and-swaps on when
//! it writes the stored state.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use vodozemac::{
    olm::{Account, AccountPickle},
    Curve25519PublicKey, Curve25519SecretKey,
};

use crate::kem::{DefaultKem, Kem};
use crate::pickle::{self, seed_box, seed_box_from, SeedBox, Version};
use crate::{sign_object, Error, KEM_KEY_ALGORITHM, MAX_REPLAY_RECORD, MAX_REUSABLE_KEYS};

// ---- section 11's numbers --------------------------------------------------------

/// One-time keys of each kind a device keeps on its home (section 11).
pub const SUPPLY_TARGET: usize = 50;
/// A device uploads more one-time keys of a kind when the count its home
/// reports falls below this (section 11).
pub const SUPPLY_LOW_WATER: u64 = 25;
/// The reusable pair is replaced every 7 days at the latest (section 11).
pub const REUSABLE_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
/// The previous reusable pair is kept this long after it was replaced, for
/// exchanges already in flight (section 11).
pub const REUSABLE_GRACE_SECS: u64 = 14 * 24 * 60 * 60;
/// After a reusable key is used, the pair is replaced within this long of the
/// device next being online (section 11). [`PrekeyStore::rotation_due`]
/// reports a used pair at once; the caller's tick must run within this time.
pub const ROTATE_AFTER_USE_SECS: u64 = 60 * 60;

/// The largest time this crate accepts, as seconds since the Unix epoch
/// (9999-12-31T23:59:59Z). A later `now`, or a pickle holding a later time,
/// is refused: a time near `u64::MAX` would make a pair that never expires.
pub const MAX_TIME: u64 = 253_402_300_799;
/// The largest value of the store's counters ([`PrekeyStore::generation`]
/// and the creation counter): 2^53 − 1, so that they survive a JavaScript
/// number. A pickle holding a larger one is refused, and a change that would
/// pass it is refused with [`Error::Exhausted`].
pub const MAX_COUNTER: u64 = (1 << 53) - 1;

/// How many one-time keys of one kind to make and upload, given the count
/// the home reports for that kind and how many are already made but not yet
/// published (section 11: keep [`SUPPLY_TARGET`], top up when the home's
/// count is below [`SUPPLY_LOW_WATER`]). The same rule serves the Curve25519
/// one-time keys and the ML-KEM one-time prekeys.
pub fn supply_shortfall(reported_on_home: u64, unpublished: usize) -> usize {
    if reported_on_home >= SUPPLY_LOW_WATER {
        return 0;
    }
    // reported < 25, so the cast cannot truncate.
    SUPPLY_TARGET
        .saturating_sub(reported_on_home as usize)
        .saturating_sub(unpublished)
}

fn check_time(now: u64) -> Result<(), Error> {
    if now > MAX_TIME {
        Err(Error::TimeOutOfRange)
    } else {
        Ok(())
    }
}

// ---- the account's fallback keys, read from the account ---------------------------

/// A working copy of an account (vodozemac's `Account` has no `Clone`): a
/// pickle round trip. The copy's secrets are erased when it is dropped.
pub(crate) fn copy_account(account: &Account) -> Account {
    Account::from_pickle(account.pickle())
}

/// The account's Curve25519 fallback keys, current and previous, as the
/// account itself holds them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FallbackKeys {
    /// The current fallback key, published or not.
    pub current: Option<Curve25519PublicKey>,
    /// The previous fallback key, until the account forgets it.
    pub previous: Option<Curve25519PublicKey>,
}

impl FallbackKeys {
    /// Whether `key` is either of them.
    pub fn contains(&self, key: &Curve25519PublicKey) -> bool {
        self.current.as_ref() == Some(key) || self.previous.as_ref() == Some(key)
    }
}

/// The part of vodozemac 0.12's account pickle that holds the fallback keys.
/// Unknown members are skipped; a missing or retyped member is an error.
#[derive(Deserialize)]
struct AccountFallbackView {
    fallback_keys: FallbackKeysView,
}

#[derive(Deserialize)]
struct FallbackKeysView {
    fallback_key: Option<FallbackKeyView>,
    previous_fallback_key: Option<FallbackKeyView>,
}

#[derive(Deserialize)]
struct FallbackKeyView {
    key: pickle::Secret32,
}

impl FallbackKeyView {
    fn public(&self) -> Curve25519PublicKey {
        Curve25519PublicKey::from(&Curve25519SecretKey::from_slice(&self.key.0))
    }
}

/// Reads the account's fallback keys from the account's own pickle: the
/// secret halves of the current and the previous fallback key, from which the
/// public halves are computed. Nothing random is drawn and the account is not
/// touched; the pickle's JSON and the secrets read from it are erased on
/// drop.
///
/// This reads vodozemac 0.12.0's pickle layout (`fallback_keys.fallback_key`
/// and `fallback_keys.previous_fallback_key`, each `{"key": [32 bytes], ..}`
/// or `null`); `tests/persistence.rs` pins it, and the current key is checked
/// against vodozemac's own `fallback_key()` whenever that returns it. A
/// layout this build does not recognise is [`Error::Malformed`], never a
/// guess.
pub fn fallback_keys(account: &Account) -> Result<FallbackKeys, Error> {
    const WHAT: &str = "account pickle: fallback keys";
    let json = pickle::to_secret_json(&account.pickle())?;
    let view: AccountFallbackView =
        serde_json::from_str(&json).map_err(|_| Error::Malformed(WHAT))?;
    let keys = FallbackKeys {
        current: view
            .fallback_keys
            .fallback_key
            .as_ref()
            .map(FallbackKeyView::public),
        previous: view
            .fallback_keys
            .previous_fallback_key
            .as_ref()
            .map(FallbackKeyView::public),
    };
    // vodozemac reports the current key itself while it is unpublished.
    if let Some(unpublished) = account.fallback_key().values().next() {
        if keys.current != Some(*unpublished) {
            return Err(Error::Malformed(WHAT));
        }
    }
    Ok(keys)
}

/// Whether `key` is one of the account's fallback keys (the responder's `FB`,
/// section 9.6), read from the account itself.
pub fn is_fallback_key(account: &Account, key: &Curve25519PublicKey) -> Result<bool, Error> {
    Ok(fallback_keys(account)?.contains(key))
}

// ---- the store ------------------------------------------------------------------------

pub(crate) struct Reusable {
    /// The Curve25519 fallback key made together with this prekey. A check
    /// value for [`PrekeyStore::check_consistency`], never used for `FB`.
    pub(crate) fallback_key: Curve25519PublicKey,
    /// A key of this pair has been used (or the home reports it claimed).
    pub(crate) used: bool,
    /// When this pair was replaced; `None` while it is the current pair.
    pub(crate) retired_at: Option<u64>,
    /// `SHA256(EK_A ‖ CT)` of every exchange accepted under this prekey.
    pub(crate) seen: HashSet<[u8; 32]>,
}

pub(crate) struct KemSecret {
    pub(crate) seed: SeedBox,
    pub(crate) made: u64,
    pub(crate) created_at: u64,
    pub(crate) published: bool,
    /// `Some` for a last-resort prekey (`LR` = 1).
    pub(crate) reusable: Option<Reusable>,
}

/// One entry of a last-resort prekey's replay record: the prekey's id and
/// `SHA256(EK_A ‖ CT)` of an exchange accepted under it. Public values; a
/// caller that keeps the replay record outside the store's pickle (one row
/// per entry) stores these.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplayEntry {
    /// The last-resort prekey's id.
    pub kem_key_id: String,
    /// `SHA256(EK_A ‖ CT)`.
    pub tag: [u8; 32],
}

/// The new last-resort prekey and fallback key, to sign and publish together,
/// and the last-resort prekeys the same call erased (whose replay entries a
/// caller that keeps them outside the pickle deletes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReusableKeys {
    /// The new last-resort ML-KEM prekey's id.
    pub kem_key_id: String,
    /// Its encapsulation key.
    pub kem_public: Vec<u8>,
    /// The new Curve25519 fallback key (now the account's current one).
    pub fallback_key: Curve25519PublicKey,
    /// Last-resort prekeys erased by this call, with their replay records.
    pub erased_kem_prekeys: Vec<String>,
}

/// Why the reusable pair is due to be replaced (section 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationReason {
    /// The account's fallback keys were changed behind the store's back:
    /// call [`PrekeyStore::retire_after_restore`], which is the only rotation
    /// that runs in this state.
    NeedsRetirement,
    /// No current pair is held: make one.
    Missing,
    /// The current last-resort prekey's replay record is full: it accepts no
    /// further exchange and is replaced at once.
    ReplayRecordFull,
    /// A key of the current pair has been used: replace within
    /// [`ROTATE_AFTER_USE_SECS`] of next being online.
    Used,
    /// The current pair is [`REUSABLE_MAX_AGE_SECS`] old.
    Expired,
}

/// What an accepted exchange changes in the store; applied by the commit or
/// written into the pickle the caller persists before it.
pub(crate) struct StoreDelta {
    pub(crate) kem_key_id: String,
    pub(crate) last_resort: bool,
    pub(crate) tag: [u8; 32],
    pub(crate) mark_used: bool,
    pub(crate) generation: u64,
    pub(crate) write_id: [u8; 16],
}

/// The responder's ML-KEM prekey secrets (64-byte seeds, never an expanded
/// key), the replay records of its last-resort prekeys, their publication
/// state, and the timing of the reusable pair.
///
/// A store belongs to one account: it records the account's Curve25519
/// identity key ([`PrekeyStore::new`]) and refuses to load or work beside
/// another.
///
/// Every change to the reusable keys goes through this store and changes the
/// account in the same call: [`PrekeyStore::rotate_reusable_keys`],
/// [`PrekeyStore::erase_expired_reusable_keys`],
/// [`PrekeyStore::retire_after_restore`]. A fallback key generated or
/// forgotten on the account any other way puts the store into the
/// [`PrekeyStore::needs_retirement`] state.
pub struct PrekeyStore<K: Kem = DefaultKem> {
    pub(crate) secrets: HashMap<String, KemSecret>,
    made: u64,
    generation: u64,
    identity: Curve25519PublicKey,
    last_accept: Option<[u8; 16]>,
    needs_retirement: bool,
    kem: PhantomData<K>,
}

impl<K: Kem> fmt::Debug for PrekeyStore<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrekeyStore")
            .field("generation", &self.generation)
            .field("kem_prekeys", &self.secrets.len())
            .field("last_resort", &self.last_resort_ids())
            .field("needs_retirement", &self.needs_retirement)
            .finish_non_exhaustive()
    }
}

impl<K: Kem> PrekeyStore<K> {
    /// An empty store for `account`, at generation 0.
    pub fn new(account: &Account) -> Self {
        Self {
            secrets: HashMap::new(),
            made: 0,
            generation: 0,
            identity: account.curve25519_key(),
            last_accept: None,
            needs_retirement: false,
            kem: PhantomData,
        }
    }

    /// The account's Curve25519 identity key this store belongs to.
    pub fn identity_key(&self) -> Curve25519PublicKey {
        self.identity
    }

    /// The store's generation: incremented by every change to it, stored in
    /// its pickle. It is the compare-and-swap value of the caller's writes:
    /// a write of state derived from generation `g` succeeds only if the
    /// stored generation is still `g` (README, "The responder's state").
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The generation the next change will have.
    pub(crate) fn next_generation(&self) -> Result<u64, Error> {
        self.generation
            .checked_add(1)
            .filter(|g| *g <= MAX_COUNTER)
            .ok_or(Error::Exhausted)
    }

    fn next_made(&self) -> Result<u64, Error> {
        self.made
            .checked_add(1)
            .filter(|m| *m <= MAX_COUNTER)
            .ok_or(Error::Exhausted)
    }

    /// Records that the account changed outside this store (one-time keys
    /// generated or marked published): increments the generation, so that
    /// an accept prepared before the change no longer matches the stored
    /// state. Call it with every change to the account that is persisted,
    /// and persist the store with it. Returns the new generation.
    pub fn record_account_change(&mut self) -> Result<u64, Error> {
        self.generation = self.next_generation()?;
        Ok(self.generation)
    }

    /// The id of the last accepted exchange written with this store
    /// (crate-internal: a prepared exchange recognises its own write).
    pub(crate) fn last_accept(&self) -> Option<[u8; 16]> {
        self.last_accept
    }

    /// Whether the account's fallback keys no longer match this store's
    /// last-resort prekeys: a fallback key was generated or forgotten on the
    /// account behind the store's back (the client library's own fallback
    /// rotation, say), or a store and account from different moments were
    /// loaded together. Set when loading or when a rotation notices it.
    ///
    /// In this state [`PrekeyStore::rotation_due`] reports
    /// [`RotationReason::NeedsRetirement`]; [`PrekeyStore::rotate_reusable_keys`]
    /// and [`PrekeyStore::erase_expired_reusable_keys`] refuse with
    /// [`Error::NeedsRetirement`]; [`PrekeyStore::retire_after_restore`]
    /// clears it. Accepting and sending work throughout: `FB` is read from
    /// the account and `LR` from this store, each from its own owner, never
    /// from the other.
    pub fn needs_retirement(&self) -> bool {
        self.needs_retirement
    }

    fn check_identity(&self, account: &Account) -> Result<(), Error> {
        if account.curve25519_key() == self.identity {
            Ok(())
        } else {
            Err(Error::Inconsistent("identity key"))
        }
    }

    /// A fresh seed and an id unused in this store. Changes nothing.
    fn fresh(&self) -> Result<(String, SeedBox), Error> {
        let mut seed = seed_box();
        getrandom::fill(seed.as_mut_slice()).map_err(|_| Error::Random)?;
        let key_id = loop {
            // 16 random bytes: unique among the device's prekeys for its life
            // without a counter that must survive a restore.
            let id = vodozemac::base64_encode(*crate::random::<16>()?);
            if !self.secrets.contains_key(&id) {
                break id;
            }
        };
        Ok((key_id, seed))
    }

    fn insert(
        &mut self,
        made: u64,
        key_id: String,
        seed: SeedBox,
        now: u64,
        reusable: Option<Reusable>,
    ) {
        self.made = made;
        self.secrets.insert(
            key_id,
            KemSecret {
                seed,
                made,
                created_at: now,
                published: false,
                reusable,
            },
        );
    }

    /// Makes a one-time ML-KEM prekey from a fresh seed, at `now` (seconds
    /// since the Unix epoch, the caller's clock). Returns `(key id, public
    /// key)`. It is unpublished until [`PrekeyStore::mark_published`].
    pub fn generate_one_time_prekey(&mut self, now: u64) -> Result<(String, Vec<u8>), Error> {
        check_time(now)?;
        let (made, generation) = (self.next_made()?, self.next_generation()?);
        let (key_id, seed) = self.fresh()?;
        let public = K::public_from_seed(&seed).to_vec();
        self.insert(made, key_id.clone(), seed, now, None);
        self.generation = generation;
        Ok((key_id, public))
    }

    fn current(&self) -> Option<(&String, &KemSecret, &Reusable)> {
        self.secrets.iter().find_map(|(id, s)| {
            s.reusable
                .as_ref()
                .filter(|r| r.retired_at.is_none())
                .map(|r| (id, s, r))
        })
    }

    fn retired(&self) -> Option<(&String, &KemSecret, &Reusable)> {
        self.secrets.iter().find_map(|(id, s)| {
            s.reusable
                .as_ref()
                .filter(|r| r.retired_at.is_some())
                .map(|r| (id, s, r))
        })
    }

    fn current_mut(&mut self) -> Option<&mut Reusable> {
        self.secrets
            .values_mut()
            .filter_map(|s| s.reusable.as_mut())
            .find(|r| r.retired_at.is_none())
    }

    /// The current last-resort prekey's id.
    pub fn current_last_resort_id(&self) -> Option<&str> {
        self.current().map(|(id, _, _)| id.as_str())
    }

    /// Before a rotation: the account is this store's and its fallback keys
    /// pair up with the store's. A mismatch of the fallback keys puts the
    /// store into the [`PrekeyStore::needs_retirement`] state.
    fn ready_to_rotate(&mut self, account: &Account) -> Result<(), Error> {
        self.check_identity(account)?;
        if self.needs_retirement {
            return Err(Error::NeedsRetirement);
        }
        if self.fallback_mismatch(account)? {
            self.needs_retirement = true;
            return Err(Error::NeedsRetirement);
        }
        Ok(())
    }

    /// The new pair's fallback key, read back from the account after the
    /// account made it. If it cannot be read (vodozemac changed its pickle
    /// layout), the account has already changed: the store is put into the
    /// needs-retirement state rather than left silently out of step.
    fn new_fallback_key(&mut self, account: &Account) -> Result<Curve25519PublicKey, Error> {
        match fallback_keys(account).map(|k| k.current) {
            Ok(Some(key)) => Ok(key),
            Ok(None) => {
                self.needs_retirement = true;
                Err(Error::Inconsistent("fallback key"))
            }
            Err(e) => {
                self.needs_retirement = true;
                Err(e)
            }
        }
    }

    /// Replaces the reusable pair (section 11): makes a new last-resort
    /// ML-KEM prekey and a new Curve25519 fallback key on `account` together,
    /// and keeps the pair they replace for [`REUSABLE_GRACE_SECS`].
    ///
    /// A device holds at most two of each, so a pair still in its grace
    /// period when this is called is erased at once (vodozemac drops the
    /// previous fallback key on the same call); its id is in
    /// [`ReusableKeys::erased_kem_prekeys`]. Rotating twice within 14 days
    /// therefore cuts the older pair's grace short; see README.
    ///
    /// Refuses, changing nothing, if `account` is not this store's
    /// ([`Error::Inconsistent`]), if its fallback keys were changed behind
    /// the store's back ([`Error::NeedsRetirement`]), if `now` is past
    /// [`MAX_TIME`], or if randomness fails.
    pub fn rotate_reusable_keys(
        &mut self,
        account: &mut Account,
        now: u64,
    ) -> Result<ReusableKeys, Error> {
        check_time(now)?;
        self.ready_to_rotate(account)?;
        let (made, generation) = (self.next_made()?, self.next_generation()?);
        let (key_id, seed) = self.fresh()?;
        let kem_public = K::public_from_seed(&seed).to_vec();
        account.generate_fallback_key();
        let fallback_key = self.new_fallback_key(account)?;
        let mut erased_kem_prekeys = Vec::new();
        if let Some(old) = self.retired().map(|(id, _, _)| id.clone()) {
            self.secrets.remove(&old);
            erased_kem_prekeys.push(old);
        }
        if let Some((id, created_at)) = self.current().map(|(id, s, _)| (id.clone(), s.created_at))
        {
            if let Some(r) = self.secrets.get_mut(&id).and_then(|s| s.reusable.as_mut()) {
                // Never before the pair was made, so a clock that went back
                // does not make a pickle that fails its own load check.
                r.retired_at = Some(now.max(created_at));
            }
        }
        self.insert(
            made,
            key_id.clone(),
            seed,
            now,
            Some(Reusable {
                fallback_key,
                used: false,
                retired_at: None,
                seen: HashSet::new(),
            }),
        );
        self.generation = generation;
        Ok(ReusableKeys {
            kem_key_id: key_id,
            kem_public,
            fallback_key,
            erased_kem_prekeys,
        })
    }

    /// Erases the previous pair if its grace period has ended at `now`: its
    /// seed and replay record here, its fallback key on the account. Returns
    /// the erased prekey's id, if any. Refuses, changing nothing, as
    /// [`PrekeyStore::rotate_reusable_keys`] does.
    pub fn erase_expired_reusable_keys(
        &mut self,
        account: &mut Account,
        now: u64,
    ) -> Result<Option<String>, Error> {
        check_time(now)?;
        self.ready_to_rotate(account)?;
        let Some(id) = self.retired().and_then(|(id, _, r)| {
            let ends = r.retired_at?.saturating_add(REUSABLE_GRACE_SECS);
            (now >= ends).then(|| id.clone())
        }) else {
            return Ok(None);
        };
        let generation = self.next_generation()?;
        self.secrets.remove(&id);
        account.forget_fallback_key();
        self.generation = generation;
        Ok(Some(id))
    }

    /// Section 11, after a restore (or when one cannot be ruled out), and the
    /// way out of the [`PrekeyStore::needs_retirement`] state: erases every
    /// last-resort prekey with its replay record and both fallback keys on
    /// the account, with no grace, and makes a new pair to publish.
    ///
    /// One-time ML-KEM prekeys are kept (SPEC section 16 records what that
    /// leaves open after a restore from an older copy). Refuses, changing
    /// nothing, only if `account` is not this store's, `now` is past
    /// [`MAX_TIME`], or randomness fails.
    pub fn retire_after_restore(
        &mut self,
        account: &mut Account,
        now: u64,
    ) -> Result<ReusableKeys, Error> {
        check_time(now)?;
        self.check_identity(account)?;
        let (made, generation) = (self.next_made()?, self.next_generation()?);
        let (key_id, seed) = self.fresh()?;
        let kem_public = K::public_from_seed(&seed).to_vec();
        // The new key pushes the current one into the previous slot (and the
        // previous one out); forgetting then erases the old current one.
        account.generate_fallback_key();
        account.forget_fallback_key();
        let fallback_key = self.new_fallback_key(account)?;
        let erased_kem_prekeys = self.last_resort_ids();
        self.secrets.retain(|_, s| s.reusable.is_none());
        self.insert(
            made,
            key_id.clone(),
            seed,
            now,
            Some(Reusable {
                fallback_key,
                used: false,
                retired_at: None,
                seen: HashSet::new(),
            }),
        );
        self.needs_retirement = false;
        self.generation = generation;
        Ok(ReusableKeys {
            kem_key_id: key_id,
            kem_public,
            fallback_key,
            erased_kem_prekeys,
        })
    }

    /// Whether the reusable keys are due to be replaced at `now`, and why.
    /// [`RotationReason::NeedsRetirement`] comes first: it is answered by
    /// [`PrekeyStore::retire_after_restore`], every other reason by
    /// [`PrekeyStore::rotate_reusable_keys`]. A clock earlier than the pair's
    /// creation is taken as "not yet 7 days".
    pub fn rotation_due(&self, now: u64) -> Option<RotationReason> {
        if self.needs_retirement {
            return Some(RotationReason::NeedsRetirement);
        }
        let Some((_, secret, r)) = self.current() else {
            return Some(RotationReason::Missing);
        };
        if r.seen.len() >= MAX_REPLAY_RECORD {
            Some(RotationReason::ReplayRecordFull)
        } else if r.used {
            Some(RotationReason::Used)
        } else if now >= secret.created_at.saturating_add(REUSABLE_MAX_AGE_SECS) {
            Some(RotationReason::Expired)
        } else {
            None
        }
    }

    /// The next time at which [`PrekeyStore::rotation_due`] or
    /// [`PrekeyStore::erase_expired_reusable_keys`] changes its answer
    /// without anything else happening: the current pair's 7th day or the
    /// previous pair's 14th day of grace, whichever is first. `None` if no
    /// reusable key is held (rotate now).
    pub fn next_deadline(&self) -> Option<u64> {
        let expires = self
            .current()
            .map(|(_, s, _)| s.created_at.saturating_add(REUSABLE_MAX_AGE_SECS));
        let grace_ends = self
            .retired()
            .and_then(|(_, _, r)| r.retired_at)
            .map(|t| t.saturating_add(REUSABLE_GRACE_SECS));
        match (expires, grace_ends) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Marks the current pair used: for when the home reports that the
    /// fallback key or the last-resort prekey was handed out (its kind is no
    /// longer among the unused fallback kinds). An accepted exchange under
    /// the current pair marks it itself. Changes nothing (and keeps the
    /// generation) if there is no current pair or it is already marked.
    pub fn mark_reusable_keys_used(&mut self) -> Result<(), Error> {
        if self.current().is_none_or(|(_, _, r)| r.used) {
            return Ok(());
        }
        let generation = self.next_generation()?;
        if let Some(r) = self.current_mut() {
            r.used = true;
        }
        self.generation = generation;
        Ok(())
    }

    /// How many one-time ML-KEM prekeys to make now, given the count the
    /// home reports ([`supply_shortfall`]).
    pub fn one_time_prekeys_to_generate(&self, reported_on_home: u64) -> usize {
        let unpublished = self
            .secrets
            .values()
            .filter(|s| s.reusable.is_none() && !s.published)
            .count();
        supply_shortfall(reported_on_home, unpublished)
    }

    /// The signed prekey object (section 4.3) for a prekey this store holds,
    /// as `{"x.mlkem768:<id>": {...}}`.
    pub fn signed_prekey(
        &self,
        account: &Account,
        user_id: &str,
        device_id: &str,
        key_id: &str,
    ) -> Result<Value, Error> {
        self.check_identity(account)?;
        let secret = self.secrets.get(key_id).ok_or(Error::UnknownKemPrekey)?;
        Ok(
            json!({ format!("{KEM_KEY_ALGORITHM}:{key_id}"): Self::signed(secret, account, user_id, device_id, key_id)? }),
        )
    }

    fn signed(
        secret: &KemSecret,
        account: &Account,
        user_id: &str,
        device_id: &str,
        key_id: &str,
    ) -> Result<Value, Error> {
        let public = K::public_from_seed(&secret.seed);
        let mut object = json!({
            "algorithm": KEM_KEY_ALGORITHM, "user_id": user_id, "device_id": device_id,
            "key_id": key_id, "key": vodozemac::base64_encode(public.as_slice()),
        });
        if secret.reusable.is_some() {
            object["fallback"] = json!(true);
        }
        sign_object(account, user_id, device_id, object)
    }

    /// Every unpublished prekey's signed object, as one map
    /// `{"x.mlkem768:<id>": {...}, ...}`, for upload.
    pub fn unpublished_signed_prekeys(
        &self,
        account: &Account,
        user_id: &str,
        device_id: &str,
    ) -> Result<Value, Error> {
        self.check_identity(account)?;
        let mut out = serde_json::Map::new();
        for (id, s) in self.secrets.iter().filter(|(_, s)| !s.published) {
            out.insert(
                format!("{KEM_KEY_ALGORITHM}:{id}"),
                Self::signed(s, account, user_id, device_id, id)?,
            );
        }
        Ok(Value::Object(out))
    }

    /// Marks every prekey held as published (after a successful upload).
    /// Changes nothing (and keeps the generation) if all already are.
    pub fn mark_published(&mut self) -> Result<(), Error> {
        if self.secrets.values().all(|s| s.published) {
            return Ok(());
        }
        let generation = self.next_generation()?;
        for s in self.secrets.values_mut() {
            s.published = true;
        }
        self.generation = generation;
        Ok(())
    }

    /// Ids of the unpublished prekeys.
    pub fn unpublished_ids(&self) -> Vec<String> {
        let mut ids: Vec<(&String, u64)> = self
            .secrets
            .iter()
            .filter(|(_, s)| !s.published)
            .map(|(id, s)| (id, s.made))
            .collect();
        ids.sort_by_key(|(_, made)| *made);
        ids.into_iter().map(|(id, _)| id.clone()).collect()
    }

    /// Ids of the last-resort prekeys held, oldest first.
    pub fn last_resort_ids(&self) -> Vec<String> {
        let mut held: Vec<(&String, u64)> = self
            .secrets
            .iter()
            .filter(|(_, s)| s.reusable.is_some())
            .map(|(id, s)| (id, s.made))
            .collect();
        held.sort_by_key(|(_, made)| *made);
        held.into_iter().map(|(id, _)| id.clone()).collect()
    }

    /// Erases a one-time prekey's seed (one the home lost, say). Last-resort
    /// prekeys are erased only with their fallback key, by the rotation
    /// functions. Returns whether a one-time prekey was erased.
    pub fn remove_one_time_prekey(&mut self, key_id: &str) -> Result<bool, Error> {
        if !self
            .secrets
            .get(key_id)
            .is_some_and(|s| s.reusable.is_none())
        {
            return Ok(false);
        }
        let generation = self.next_generation()?;
        self.secrets.remove(key_id);
        self.generation = generation;
        Ok(true)
    }

    /// Number of ML-KEM prekeys held.
    pub fn len(&self) -> usize {
        self.secrets.len()
    }

    /// Whether no ML-KEM prekey is held.
    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }

    /// Entries in a last-resort prekey's replay record.
    pub fn replay_record_len(&self, key_id: &str) -> usize {
        self.secrets
            .get(key_id)
            .and_then(|s| s.reusable.as_ref())
            .map_or(0, |r| r.seen.len())
    }

    /// Every replay entry held, for a caller that stores the replay records
    /// outside the pickle ([`PrekeyStore::pickle_without_replay`]), sorted.
    pub fn replay_entries(&self) -> Vec<ReplayEntry> {
        let mut out: Vec<ReplayEntry> = self
            .secrets
            .iter()
            .filter_map(|(id, s)| s.reusable.as_ref().map(|r| (id, r)))
            .flat_map(|(id, r)| {
                r.seen.iter().map(|tag| ReplayEntry {
                    kem_key_id: id.clone(),
                    tag: *tag,
                })
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// Whether the account's fallback keys differ from the ones this store
    /// noted beside its last-resort prekeys.
    fn fallback_mismatch(&self, account: &Account) -> Result<bool, Error> {
        let held = fallback_keys(account)?;
        let current = self.current().map(|(_, _, r)| r.fallback_key);
        let previous = self.retired().map(|(_, _, r)| r.fallback_key);
        Ok(held.current != current || held.previous != previous)
    }

    /// Checks that this store and `account` describe the same reusable keys:
    /// the account is the one the store belongs to, the current last-resort
    /// prekey was made with the account's current fallback key and the
    /// previous one with its previous fallback key, and there is no fallback
    /// key on either side without its partner.
    pub fn check_consistency(&self, account: &Account) -> Result<(), Error> {
        self.check_identity(account)?;
        if self.fallback_mismatch(account)? {
            return Err(Error::Inconsistent("fallback keys"));
        }
        Ok(())
    }

    /// Known-answer builds only: holds `seed` under the chosen `key_id`, as
    /// a one-time or a (current) last-resort prekey, so that a handshake
    /// vector's prekey can be put through the responder's steps.
    #[cfg(feature = "kat")]
    pub(crate) fn kat_insert(
        &mut self,
        key_id: &str,
        seed: &[u8; crate::kem::SEED_LEN],
        last_resort: bool,
        fallback_key: Curve25519PublicKey,
    ) {
        let reusable = last_resort.then(|| Reusable {
            fallback_key,
            used: false,
            retired_at: None,
            seen: HashSet::new(),
        });
        let made = self.made + 1;
        self.insert(made, key_id.to_owned(), seed_box_from(seed), 0, reusable);
        self.generation += 1;
    }

    // ---- an accepted exchange -------------------------------------------------------

    /// Puts an accepted exchange's changes into memory. The caller checked
    /// that the store is at the generation the delta was prepared from.
    pub(crate) fn apply(&mut self, delta: &StoreDelta) {
        if delta.last_resort {
            if let Some(r) = self
                .secrets
                .get_mut(&delta.kem_key_id)
                .and_then(|s| s.reusable.as_mut())
            {
                r.seen.insert(delta.tag);
            }
        } else {
            self.secrets.remove(&delta.kem_key_id);
        }
        if delta.mark_used {
            if let Some(r) = self.current_mut() {
                r.used = true;
            }
        }
        self.generation = delta.generation;
        self.last_accept = Some(delta.write_id);
    }

    // ---- the pickles ----------------------------------------------------------------

    /// The store as a serializable value, replay records included, for the
    /// caller to keep with the account under the account's at-rest
    /// encryption (section 13). Its size grows with the replay records (up
    /// to 32 bytes × [`MAX_REPLAY_RECORD`] per last-resort prekey); see
    /// [`PrekeyStore::pickle_without_replay`].
    pub fn pickle(&self) -> PrekeyStorePickle {
        self.pickle_with(None, true)
    }

    /// The store without its replay records: each last-resort prekey carries
    /// only the count of its entries. Its size is bounded by the number of
    /// prekeys held, not by the replay records, which the caller stores
    /// separately ([`PrekeyStore::replay_entries`], one row per entry) and
    /// passes back to [`PrekeyStore::from_pickle_with_replay`].
    pub fn pickle_without_replay(&self) -> PrekeyStorePickle {
        self.pickle_with(None, false)
    }

    /// The pickle of this store, or of this store with `delta` applied.
    pub(crate) fn pickle_with(
        &self,
        delta: Option<&StoreDelta>,
        inline_replay: bool,
    ) -> PrekeyStorePickle {
        let erased = delta
            .filter(|d| !d.last_resort)
            .map(|d| d.kem_key_id.as_str());
        let added = delta
            .filter(|d| d.last_resort)
            .map(|d| (d.kem_key_id.as_str(), d.tag));
        let mark_used = delta.is_some_and(|d| d.mark_used);
        let mut prekeys: Vec<PrekeyPickle> = self
            .secrets
            .iter()
            .filter(|(id, _)| Some(id.as_str()) != erased)
            .map(|(id, s)| PrekeyPickle {
                key_id: id.clone(),
                seed: seed_box_from(&s.seed),
                made: s.made,
                created_at: s.created_at,
                published: s.published,
                last_resort: s.reusable.as_ref().map(|r| {
                    let add = added
                        .filter(|(kid, tag)| *kid == id.as_str() && !r.seen.contains(tag))
                        .map(|(_, tag)| tag);
                    let replay = inline_replay.then(|| {
                        let mut v: Vec<[u8; 32]> = r.seen.iter().copied().chain(add).collect();
                        v.sort_unstable();
                        v
                    });
                    LastResortPickle {
                        fallback_key: r.fallback_key,
                        used: r.used || (mark_used && r.retired_at.is_none()),
                        retired_at: r.retired_at,
                        replay_len: r.seen.len() + usize::from(add.is_some()),
                        replay,
                    }
                }),
            })
            .collect();
        prekeys.sort_by_key(|p| p.made);
        PrekeyStorePickle {
            version: Version,
            identity: self.identity,
            generation: delta.map_or(self.generation, |d| d.generation),
            made: self.made,
            last_accept: delta.map_or(self.last_accept, |d| Some(d.write_id)),
            prekeys,
        }
    }

    /// Restores a store from its pickle, replay records inline, beside the
    /// account it was stored with.
    ///
    /// Refused: a malformed or out-of-range pickle ([`Error::Malformed`]); a
    /// store that belongs to another account, by identity key
    /// ([`Error::Inconsistent`]); a pickle made by
    /// [`PrekeyStore::pickle_without_replay`] whose last-resort prekeys have
    /// entries ([`Error::Malformed`]: use
    /// [`PrekeyStore::from_pickle_with_replay`]).
    ///
    /// Not refused: an account whose fallback keys were changed behind the
    /// store's back. The store loads with
    /// [`PrekeyStore::needs_retirement`] set.
    pub fn from_pickle(pickle: PrekeyStorePickle, account: &Account) -> Result<Self, Error> {
        Self::load(pickle, None, account)
    }

    /// Restores a store from a pickle made by
    /// [`PrekeyStore::pickle_without_replay`] and the replay entries the
    /// caller stored separately. Each last-resort prekey must receive exactly
    /// as many distinct entries as its pickle counts, and every entry must
    /// name a last-resort prekey in the pickle; otherwise
    /// [`Error::Inconsistent`]. Otherwise as [`PrekeyStore::from_pickle`].
    pub fn from_pickle_with_replay(
        pickle: PrekeyStorePickle,
        entries: impl IntoIterator<Item = ReplayEntry>,
        account: &Account,
    ) -> Result<Self, Error> {
        let mut by_key: HashMap<String, HashSet<[u8; 32]>> = HashMap::new();
        for e in entries {
            if !by_key.entry(e.kem_key_id).or_default().insert(e.tag) {
                return Err(Error::Inconsistent("replay entries: repeated"));
            }
        }
        Self::load(pickle, Some(by_key), account)
    }

    fn load(
        pickle: PrekeyStorePickle,
        mut entries: Option<HashMap<String, HashSet<[u8; 32]>>>,
        account: &Account,
    ) -> Result<Self, Error> {
        const BAD: Error = Error::Malformed("prekey store pickle");
        let PrekeyStorePickle {
            identity,
            generation,
            made,
            last_accept,
            prekeys,
            ..
        } = pickle;
        if made > MAX_COUNTER || generation > MAX_COUNTER {
            return Err(Error::Malformed("prekey store pickle: counter"));
        }
        if identity != account.curve25519_key() {
            return Err(Error::Inconsistent("identity key"));
        }
        let mut secrets = HashMap::with_capacity(prekeys.len());
        let mut counters = HashSet::with_capacity(prekeys.len());
        let (mut current, mut retired) = (None, None);
        for p in prekeys {
            if p.made == 0 || p.made > made || !counters.insert(p.made) {
                return Err(Error::Malformed("prekey store pickle: counter"));
            }
            if p.key_id.is_empty() || u16::try_from(p.key_id.len()).is_err() {
                return Err(Error::Malformed("prekey store pickle: key id"));
            }
            if p.created_at > MAX_TIME {
                return Err(Error::Malformed("prekey store pickle: time"));
            }
            let reusable = match p.last_resort {
                None => None,
                Some(l) => {
                    if l.retired_at
                        .is_some_and(|t| t > MAX_TIME || t < p.created_at)
                    {
                        return Err(Error::Malformed("prekey store pickle: time"));
                    }
                    if l.replay_len > MAX_REPLAY_RECORD {
                        return Err(BAD);
                    }
                    let seen: HashSet<[u8; 32]> = match (l.replay, entries.as_mut()) {
                        (Some(inline), None) => inline.into_iter().collect(),
                        (None, None) if l.replay_len == 0 => HashSet::new(),
                        (None, None) => {
                            return Err(Error::Malformed(
                                "prekey store pickle: replay records kept separately",
                            ))
                        }
                        (None, Some(separate)) => separate.remove(&p.key_id).unwrap_or_default(),
                        (Some(_), Some(_)) => {
                            return Err(Error::Malformed(
                                "prekey store pickle: replay records inline",
                            ))
                        }
                    };
                    if seen.len() != l.replay_len {
                        return Err(Error::Inconsistent("replay entries: count"));
                    }
                    Some(Reusable {
                        fallback_key: l.fallback_key,
                        used: l.used,
                        retired_at: l.retired_at,
                        seen,
                    })
                }
            };
            if let Some(r) = &reusable {
                let slot = if r.retired_at.is_some() {
                    &mut retired
                } else {
                    &mut current
                };
                if slot.replace(p.made).is_some() {
                    return Err(Error::Malformed("prekey store pickle: reusable keys"));
                }
            }
            let secret = KemSecret {
                seed: p.seed,
                made: p.made,
                created_at: p.created_at,
                published: p.published,
                reusable,
            };
            if secrets.insert(p.key_id, secret).is_some() {
                return Err(Error::Malformed("prekey store pickle: key id"));
            }
        }
        if entries.is_some_and(|rest| rest.values().any(|tags| !tags.is_empty())) {
            return Err(Error::Inconsistent("replay entries: unknown prekey"));
        }
        // At most two last-resort prekeys: the current one and, only beside
        // it, the older previous one.
        match (current, retired) {
            (None, Some(_)) => return Err(Error::Malformed("prekey store pickle: reusable keys")),
            (Some(c), Some(r)) if r >= c => {
                return Err(Error::Malformed("prekey store pickle: reusable keys"))
            }
            _ => {}
        }
        debug_assert!(
            secrets.values().filter(|s| s.reusable.is_some()).count() <= MAX_REUSABLE_KEYS
        );
        let mut store = Self {
            secrets,
            made,
            generation,
            identity,
            last_accept,
            needs_retirement: false,
            kem: PhantomData,
        };
        // A fallback key changed behind the store's back is recoverable:
        // load, and report it.
        store.needs_retirement = store.fallback_mismatch(account)?;
        Ok(store)
    }
}

// ---- the pickles ------------------------------------------------------------------------

/// The version of [`PrekeyStorePickle`] this build writes and reads.
pub const PREKEY_STORE_PICKLE_VERSION: u32 = 1;
/// The version of [`DevicePickle`] this build writes and reads.
pub const DEVICE_PICKLE_VERSION: u32 = 1;

/// A [`PrekeyStore`] in a form that implements `serde::Serialize` and
/// `serde::Deserialize`, like vodozemac's `AccountPickle`: the caller stores
/// it under its own at-rest encryption, with the account, never in a backup
/// that leaves the device (section 13). It holds the seeds, which are erased
/// when it is dropped and never shown by `Debug`.
///
/// It carries `"version": 1`; any other version is refused, never read as a
/// default. Unknown members are refused.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrekeyStorePickle {
    version: Version<PREKEY_STORE_PICKLE_VERSION>,
    #[serde(with = "pickle::curve_b64")]
    identity: Curve25519PublicKey,
    generation: u64,
    made: u64,
    #[serde(with = "pickle::id16_opt")]
    last_accept: Option<[u8; 16]>,
    prekeys: Vec<PrekeyPickle>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrekeyPickle {
    key_id: String,
    #[serde(with = "pickle::seed")]
    seed: SeedBox,
    made: u64,
    created_at: u64,
    published: bool,
    last_resort: Option<LastResortPickle>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LastResortPickle {
    #[serde(with = "pickle::curve_b64")]
    fallback_key: Curve25519PublicKey,
    used: bool,
    retired_at: Option<u64>,
    /// Entries in the replay record, whether inline or kept separately.
    replay_len: usize,
    /// The replay record inline, or `null` when the caller keeps it
    /// separately.
    #[serde(with = "pickle::replay_opt")]
    replay: Option<Vec<[u8; 32]>>,
}

impl fmt::Debug for PrekeyStorePickle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrekeyStorePickle")
            .field("version", &self.version)
            .field("generation", &self.generation)
            .field("prekeys", &self.prekeys.len())
            .finish_non_exhaustive()
    }
}

impl PrekeyStorePickle {
    /// A copy (seeds copied heap to heap).
    pub(crate) fn duplicate(&self) -> Self {
        Self {
            version: Version,
            identity: self.identity,
            generation: self.generation,
            made: self.made,
            last_accept: self.last_accept,
            prekeys: self
                .prekeys
                .iter()
                .map(|p| PrekeyPickle {
                    key_id: p.key_id.clone(),
                    seed: seed_box_from(&p.seed),
                    made: p.made,
                    created_at: p.created_at,
                    published: p.published,
                    last_resort: p.last_resort.as_ref().map(|l| LastResortPickle {
                        fallback_key: l.fallback_key,
                        used: l.used,
                        retired_at: l.retired_at,
                        replay_len: l.replay_len,
                        replay: l.replay.clone(),
                    }),
                })
                .collect(),
        }
    }

    /// The generation of the store this pickle holds.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The pickle as JSON, in a buffer that is erased on drop.
    pub fn to_json(&self) -> Result<zeroize::Zeroizing<String>, Error> {
        pickle::to_secret_json(self)
    }

    /// A pickle from JSON. An unknown `version` is
    /// [`Error::UnknownPickleVersion`].
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let v = pickle::json_version(json)?;
        if v != PREKEY_STORE_PICKLE_VERSION {
            return Err(Error::UnknownPickleVersion(v));
        }
        serde_json::from_str(json).map_err(|_| Error::Malformed("prekey store pickle"))
    }
}

/// An account and its prekey store as one value, so they are always written
/// and read together. Carries `"version": 1`. Its own members and the
/// store's are strict (unknown members refused); the `account` member is
/// vodozemac's `AccountPickle`, which skips members it does not know.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicePickle {
    version: Version<DEVICE_PICKLE_VERSION>,
    account: AccountPickle,
    prekeys: PrekeyStorePickle,
}

impl fmt::Debug for DevicePickle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevicePickle")
            .field("version", &self.version)
            .field("prekeys", &self.prekeys)
            .finish_non_exhaustive()
    }
}

impl DevicePickle {
    pub(crate) fn new(account: AccountPickle, prekeys: PrekeyStorePickle) -> Self {
        Self {
            version: Version,
            account,
            prekeys,
        }
    }

    /// The generation of the store this pickle holds: the value to
    /// compare-and-swap on when writing it.
    pub fn generation(&self) -> u64 {
        self.prekeys.generation
    }

    /// The pickle as JSON, in a buffer that is erased on drop.
    pub fn to_json(&self) -> Result<zeroize::Zeroizing<String>, Error> {
        pickle::to_secret_json(self)
    }

    /// A pickle from JSON. An unknown `version` is
    /// [`Error::UnknownPickleVersion`].
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let v = pickle::json_version(json)?;
        if v != DEVICE_PICKLE_VERSION {
            return Err(Error::UnknownPickleVersion(v));
        }
        serde_json::from_str(json).map_err(|_| Error::Malformed("device pickle"))
    }
}

/// Pickles an account and its prekey store together, replay records inline.
pub fn pickle_device<K: Kem>(account: &Account, store: &PrekeyStore<K>) -> DevicePickle {
    DevicePickle::new(account.pickle(), store.pickle())
}

/// Pickles an account and its prekey store together, replay records left
/// out ([`PrekeyStore::pickle_without_replay`]).
pub fn pickle_device_without_replay<K: Kem>(
    account: &Account,
    store: &PrekeyStore<K>,
) -> DevicePickle {
    DevicePickle::new(account.pickle(), store.pickle_without_replay())
}

/// Restores an account and its prekey store ([`PrekeyStore::from_pickle`]):
/// a store that belongs to another account is refused; one whose fallback
/// keys were changed behind its back loads with
/// [`PrekeyStore::needs_retirement`] set.
pub fn unpickle_device<K: Kem>(pickle: DevicePickle) -> Result<(Account, PrekeyStore<K>), Error> {
    let account = Account::from_pickle(pickle.account);
    let store = PrekeyStore::from_pickle(pickle.prekeys, &account)?;
    Ok((account, store))
}

/// Restores an account and its prekey store from a pickle made without the
/// replay records and the entries stored separately
/// ([`PrekeyStore::from_pickle_with_replay`]).
pub fn unpickle_device_with_replay<K: Kem>(
    pickle: DevicePickle,
    entries: impl IntoIterator<Item = ReplayEntry>,
) -> Result<(Account, PrekeyStore<K>), Error> {
    let account = Account::from_pickle(pickle.account);
    let store = PrekeyStore::from_pickle_with_replay(pickle.prekeys, entries, &account)?;
    Ok((account, store))
}

/// SHA-256 over the serialized account: equal digests mean the account did
/// not change between two calls. Its cost follows the account's size, which
/// the device's own key generation sets (vodozemac 0.12 keeps at most 5,000
/// one-time keys and two fallback keys) and an accepted exchange only
/// shrinks; never the replay records. `None` if serializing failed
/// (it cannot: writing to a digest does not fail), which callers treat as a
/// refusal.
pub(crate) fn account_digest(account: &Account) -> Option<[u8; 32]> {
    use sha2::Digest;
    let mut w = pickle::DigestWriter(sha2::Sha256::new());
    serde_json::to_writer(&mut w, &account.pickle()).ok()?;
    Some(w.0.finalize().into())
}
