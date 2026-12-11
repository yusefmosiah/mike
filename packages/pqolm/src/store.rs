//! The responder's ML-KEM prekeys (sections 3, 11 and 13): the seeds, the
//! replay records of the last-resort prekeys, publication state, the
//! rotation of the reusable keys, and the pickle that persists all of it.
//!
//! The Curve25519 fallback keys are the account's. This store does not keep
//! a second list of them: whether a key is a fallback key, and which is the
//! current and which the previous one, is read from the vodozemac account
//! itself ([`fallback_keys`]). The store only notes, beside each last-resort
//! prekey, the fallback key made with it, and [`PrekeyStore::check_consistency`]
//! refuses a store and an account whose reusable keys no longer pair up.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use vodozemac::{
    olm::{Account, AccountPickle},
    Curve25519PublicKey,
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

/// Reads the account's fallback keys through vodozemac's public API, on a
/// throwaway copy: `generate_fallback_key` returns the public half of the
/// key it pushes out of the previous slot, so generating twice on the copy
/// names the previous key and then the current one. The account is not
/// touched; the copy and the two keys made on it are erased on drop.
pub fn fallback_keys(account: &Account) -> FallbackKeys {
    let mut copy = copy_account(account);
    let previous = copy.generate_fallback_key();
    let current = copy.generate_fallback_key();
    FallbackKeys { current, previous }
}

/// Whether `key` is one of the account's fallback keys (the responder's `FB`,
/// section 9.6), read from the account itself.
pub fn is_fallback_key(account: &Account, key: &Curve25519PublicKey) -> bool {
    fallback_keys(account).contains(key)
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

impl KemSecret {
    fn duplicate(&self) -> Self {
        Self {
            seed: seed_box_from(&self.seed),
            made: self.made,
            created_at: self.created_at,
            published: self.published,
            reusable: self.reusable.as_ref().map(|r| Reusable {
                fallback_key: r.fallback_key,
                used: r.used,
                retired_at: r.retired_at,
                seen: r.seen.clone(),
            }),
        }
    }
}

/// The new last-resort prekey and fallback key, to sign and publish together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReusableKeys {
    /// The new last-resort ML-KEM prekey's id.
    pub kem_key_id: String,
    /// Its encapsulation key.
    pub kem_public: Vec<u8>,
    /// The new Curve25519 fallback key (now the account's current one).
    pub fallback_key: Curve25519PublicKey,
}

/// Why the reusable pair is due to be replaced (section 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationReason {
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

/// The responder's ML-KEM prekey secrets (64-byte seeds, never an expanded
/// key), the replay records of its last-resort prekeys, their publication
/// state, and the timing of the reusable pair.
///
/// Every change to the reusable keys goes through this store and changes the
/// account in the same call: [`PrekeyStore::rotate_reusable_keys`],
/// [`PrekeyStore::erase_expired_reusable_keys`],
/// [`PrekeyStore::retire_after_restore`]. Persist the account and the store
/// together ([`pickle_device`], or [`PrekeyStore::pickle`] beside the
/// account's pickle); loading checks that they agree.
pub struct PrekeyStore<K: Kem = DefaultKem> {
    pub(crate) secrets: HashMap<String, KemSecret>,
    made: u64,
    kem: PhantomData<K>,
}

impl<K: Kem> Default for PrekeyStore<K> {
    fn default() -> Self {
        Self {
            secrets: HashMap::new(),
            made: 0,
            kem: PhantomData,
        }
    }
}

impl<K: Kem> fmt::Debug for PrekeyStore<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrekeyStore")
            .field("kem_prekeys", &self.secrets.len())
            .field("last_resort", &self.last_resort_ids())
            .finish_non_exhaustive()
    }
}

impl<K: Kem> PrekeyStore<K> {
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

    fn insert(&mut self, key_id: String, seed: SeedBox, now: u64, reusable: Option<Reusable>) {
        self.made += 1;
        self.secrets.insert(
            key_id,
            KemSecret {
                seed,
                made: self.made,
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
        let (key_id, seed) = self.fresh()?;
        let public = K::public_from_seed(&seed).to_vec();
        self.insert(key_id.clone(), seed, now, None);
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

    /// Replaces the reusable pair (section 11): makes a new last-resort
    /// ML-KEM prekey and a new Curve25519 fallback key on `account` together,
    /// and keeps the pair they replace for [`REUSABLE_GRACE_SECS`].
    ///
    /// A device holds at most two of each, so a pair still in its grace
    /// period when this is called is erased at once (vodozemac drops the
    /// previous fallback key on the same call). Rotating twice within 14 days
    /// therefore cuts the older pair's grace short; see README.
    ///
    /// Refuses, changing nothing, if the store and the account do not agree
    /// ([`PrekeyStore::check_consistency`]) or randomness fails.
    pub fn rotate_reusable_keys(
        &mut self,
        account: &mut Account,
        now: u64,
    ) -> Result<ReusableKeys, Error> {
        self.check_consistency(account)?;
        let (key_id, seed) = self.fresh()?;
        let kem_public = K::public_from_seed(&seed).to_vec();
        // Nothing below can fail.
        account.generate_fallback_key();
        let Some(fallback_key) = account.fallback_key().into_values().next() else {
            // A key generated a moment ago is unpublished, so the account
            // returns it; if it did not, the next consistency check refuses.
            return Err(Error::Inconsistent("fallback key"));
        };
        if let Some(old) = self.retired().map(|(id, _, _)| id.clone()) {
            self.secrets.remove(&old);
        }
        if let Some(current) = self.current_mut() {
            current.retired_at = Some(now);
        }
        self.insert(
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
        Ok(ReusableKeys {
            kem_key_id: key_id,
            kem_public,
            fallback_key,
        })
    }

    /// Erases the previous pair if its grace period has ended at `now`: its
    /// seed and replay record here, its fallback key on the account. Returns
    /// whether anything was erased. Refuses, changing nothing, if the store
    /// and the account do not agree.
    pub fn erase_expired_reusable_keys(
        &mut self,
        account: &mut Account,
        now: u64,
    ) -> Result<bool, Error> {
        self.check_consistency(account)?;
        let Some(id) = self.retired().and_then(|(id, _, r)| {
            let ends = r.retired_at?.saturating_add(REUSABLE_GRACE_SECS);
            (now >= ends).then(|| id.clone())
        }) else {
            return Ok(false);
        };
        self.secrets.remove(&id);
        account.forget_fallback_key();
        Ok(true)
    }

    /// Section 11, after a restore (or when one cannot be ruled out): erases
    /// every last-resort prekey with its replay record and both fallback keys
    /// on the account, with no grace, and makes a new pair to publish.
    ///
    /// This does not check consistency first: it is also the way to bring an
    /// account whose fallback keys were made outside this store into line.
    pub fn retire_after_restore(
        &mut self,
        account: &mut Account,
        now: u64,
    ) -> Result<ReusableKeys, Error> {
        let (key_id, seed) = self.fresh()?;
        let kem_public = K::public_from_seed(&seed).to_vec();
        // The new key pushes the current one into the previous slot (and the
        // previous one out); forgetting then erases the old current one.
        account.generate_fallback_key();
        account.forget_fallback_key();
        let Some(fallback_key) = account.fallback_key().into_values().next() else {
            return Err(Error::Inconsistent("fallback key"));
        };
        self.secrets.retain(|_, s| s.reusable.is_none());
        self.insert(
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
        Ok(ReusableKeys {
            kem_key_id: key_id,
            kem_public,
            fallback_key,
        })
    }

    /// Whether the current pair is due to be replaced at `now`, and why.
    /// A clock earlier than the pair's creation is taken as "not yet 7 days".
    pub fn rotation_due(&self, now: u64) -> Option<RotationReason> {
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
    /// the current pair marks it itself.
    pub fn mark_reusable_keys_used(&mut self) {
        if let Some(r) = self.current_mut() {
            r.used = true;
        }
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
    pub fn mark_published(&mut self) {
        for s in self.secrets.values_mut() {
            s.published = true;
        }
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
    pub fn remove_one_time_prekey(&mut self, key_id: &str) -> bool {
        if self
            .secrets
            .get(key_id)
            .is_some_and(|s| s.reusable.is_none())
        {
            self.secrets.remove(key_id);
            true
        } else {
            false
        }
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

    /// Checks that this store and `account` describe the same reusable keys:
    /// the current last-resort prekey was made with the account's current
    /// fallback key and the previous one with its previous fallback key, and
    /// there is no fallback key on either side without its partner. A
    /// fallback key generated or forgotten on the account behind the store's
    /// back fails here.
    pub fn check_consistency(&self, account: &Account) -> Result<(), Error> {
        let held = fallback_keys(account);
        let current = self.current().map(|(_, _, r)| r.fallback_key);
        let previous = self.retired().map(|(_, _, r)| r.fallback_key);
        if held.current != current {
            return Err(Error::Inconsistent("current fallback key"));
        }
        if held.previous != previous {
            return Err(Error::Inconsistent("previous fallback key"));
        }
        Ok(())
    }

    /// Known-answer builds only: holds `seed` under the chosen `key_id`, as
    /// a one-time or a (current) last-resort prekey, so that a handshake
    /// vector's prekey can be put through [`crate::create_inbound`]'s steps.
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
        self.insert(key_id.to_owned(), seed_box_from(seed), 0, reusable);
    }

    /// A copy of this store (seeds copied heap to heap).
    pub(crate) fn duplicate(&self) -> Self {
        Self {
            secrets: self
                .secrets
                .iter()
                .map(|(id, s)| (id.clone(), s.duplicate()))
                .collect(),
            made: self.made,
            kem: PhantomData,
        }
    }

    /// The store as a serializable value, for the caller to keep with the
    /// account under the account's at-rest encryption (section 13).
    pub fn pickle(&self) -> PrekeyStorePickle {
        let mut prekeys: Vec<PrekeyPickle> = self
            .secrets
            .iter()
            .map(|(id, s)| PrekeyPickle {
                key_id: id.clone(),
                seed: seed_box_from(&s.seed),
                made: s.made,
                created_at: s.created_at,
                published: s.published,
                last_resort: s.reusable.as_ref().map(|r| {
                    let mut replay: Vec<[u8; 32]> = r.seen.iter().copied().collect();
                    replay.sort_unstable();
                    LastResortPickle {
                        fallback_key: r.fallback_key,
                        used: r.used,
                        retired_at: r.retired_at,
                        replay,
                    }
                }),
            })
            .collect();
        prekeys.sort_by_key(|p| p.made);
        PrekeyStorePickle {
            version: Version,
            made: self.made,
            prekeys,
        }
    }

    /// Restores a store from its pickle and checks it against the account it
    /// was stored with ([`PrekeyStore::check_consistency`]).
    pub fn from_pickle(pickle: PrekeyStorePickle, account: &Account) -> Result<Self, Error> {
        let store = Self::from_pickle_unchecked(pickle)?;
        store.check_consistency(account)?;
        Ok(store)
    }

    /// The structural checks of a pickle, without the account.
    fn from_pickle_unchecked(pickle: PrekeyStorePickle) -> Result<Self, Error> {
        let PrekeyStorePickle { made, prekeys, .. } = pickle;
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
            let reusable = p.last_resort.map(|l| Reusable {
                fallback_key: l.fallback_key,
                used: l.used,
                retired_at: l.retired_at,
                seen: l.replay.into_iter().collect(),
            });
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
        Ok(Self {
            secrets,
            made,
            kem: PhantomData,
        })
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
/// default.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrekeyStorePickle {
    version: Version<PREKEY_STORE_PICKLE_VERSION>,
    made: u64,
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
    #[serde(with = "pickle::replay")]
    replay: Vec<[u8; 32]>,
}

impl fmt::Debug for PrekeyStorePickle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrekeyStorePickle")
            .field("version", &self.version)
            .field("prekeys", &self.prekeys.len())
            .finish_non_exhaustive()
    }
}

impl PrekeyStorePickle {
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
/// and read together. Carries `"version": 1`.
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

/// Pickles an account and its prekey store together.
pub fn pickle_device<K: Kem>(account: &Account, store: &PrekeyStore<K>) -> DevicePickle {
    DevicePickle {
        version: Version,
        account: account.pickle(),
        prekeys: store.pickle(),
    }
}

/// Restores an account and its prekey store, refusing a pair that does not
/// agree ([`PrekeyStore::check_consistency`]).
pub fn unpickle_device<K: Kem>(pickle: DevicePickle) -> Result<(Account, PrekeyStore<K>), Error> {
    let account = Account::from_pickle(pickle.account);
    let store = PrekeyStore::from_pickle(pickle.prekeys, &account)?;
    Ok((account, store))
}

/// SHA-256 over the serialized account and store: equal digests mean the
/// state did not change between two calls. `None` if serializing failed
/// (it cannot: writing to a digest does not fail and the map keys are ones
/// serde_json accepts), which the callers treat as a refusal.
pub(crate) fn state_digest<K: Kem>(account: &Account, store: &PrekeyStore<K>) -> Option<[u8; 32]> {
    use sha2::Digest;
    let mut w = pickle::DigestWriter(sha2::Sha256::new());
    serde_json::to_writer(&mut w, &account.pickle()).ok()?;
    serde_json::to_writer(&mut w, &store.pickle()).ok()?;
    Some(w.0.finalize().into())
}
