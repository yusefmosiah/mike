//! Hybrid session set-up for Olm: Olm's three X25519 agreements plus one
//! ML-KEM-768 (FIPS 203) encapsulation, seeding an ordinary Olm session.
//!
//! Written to `SPEC.md` in this package (revision 3, session algorithm
//! `x.olm-mlkem768.v3`). It sits outside vodozemac, on its `low-level-api`
//! feature. Unreviewed and unaudited: see README.md.
//!
//! There is no classical path here. Nothing in this crate creates an Olm
//! session except from the hybrid derivation, and every entry point takes
//! the signed objects whole: there is no way to start a handshake from bare
//! public keys.

#![deny(missing_docs)]

pub mod event;
pub mod kem;
pub mod maintenance;
mod pickle;
mod schedule;
mod store;
#[cfg(feature = "wasm")]
mod web;

#[cfg(feature = "kat")]
pub mod kat;
#[cfg(feature = "kat")]
pub mod vectors;
#[cfg(feature = "kat")]
pub use schedule::{schedule, RootAndChain, Transcript};
#[cfg(not(feature = "kat"))]
use schedule::{schedule, Transcript};

pub use schedule::Party;
pub use store::{
    fallback_keys, is_fallback_key, supply_shortfall, unpickle_device, unpickle_device_with_replay,
    DevicePickle, FallbackKeys, PickleHead, PrekeyStore, PrekeyStorePickle, ReplayEntry,
    ReusableKeys, RotationReason, DEVICE_PICKLE_VERSION, MAX_COUNTER, MAX_ONE_TIME_PREKEYS,
    MAX_TIME, PREKEY_STORE_PICKLE_VERSION, REUSABLE_GRACE_SECS, REUSABLE_MAX_AGE_SECS,
    ROTATE_AFTER_USE_SECS, SUPPLY_LOW_WATER, SUPPLY_TARGET, WRITE_HISTORY,
};
#[cfg(feature = "kat")]
pub use store::{pickle_device, pickle_device_without_replay};

use std::fmt;
use std::marker::PhantomData;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use vodozemac::{
    olm::{
        Account, AccountPickle, OlmMessage, PreKeyMessage, Session, SessionConfig, SessionKeys,
        SessionPickle,
    },
    Curve25519PublicKey, Curve25519SecretKey, Ed25519PublicKey, Ed25519Signature,
};
use zeroize::Zeroizing;

use kem::{DefaultKem, Kem, CIPHERTEXT_LEN, PUBLIC_LEN};
use store::{account_digest, copy_account, StoreDelta};

// ---- names ---------------------------------------------------------------------

/// The session algorithm: named in the device's `algorithms` list, in every
/// key message, in every stored session's record, and (through [`LABEL`]) in
/// the key derivation.
pub const ALGORITHM: &str = "x.olm-mlkem768.v3";
/// The key algorithm of an ML-KEM-768 prekey (upload, claim, the signed
/// prekey object, and the key derivation).
pub const KEM_KEY_ALGORITHM: &str = "x.mlkem768";
/// Domain-separation label: the first field of the key derivation's `info`.
pub const LABEL: &str = "x.olm-mlkem768.v3 root and chain";
/// The `m.room.encryption` algorithm of a room whose keys travel only over
/// this protocol (Megolm unchanged).
pub const ROOM_ALGORITHM: &str = "x.megolm.v1.aes-sha2.olm-mlkem768";
/// The member of a to-device event's content that carries the prekey id and
/// the ML-KEM ciphertext.
pub const KEM_CONTENT_FIELD: &str = "x.kem";
/// The Curve25519 one-time and fallback key kind, as Matrix names it.
pub const SIGNED_CURVE25519: &str = "signed_curve25519";

/// Every name this crate puts on the wire or into a key. The name-neutrality
/// guard (`tests/labels.rs`) checks each of them.
pub const WIRE_NAMES: &[&str] = &[
    ALGORITHM,
    KEM_KEY_ALGORITHM,
    LABEL,
    ROOM_ALGORITHM,
    KEM_CONTENT_FIELD,
    SIGNED_CURVE25519,
];

/// ML-KEM-768 encapsulation key length.
pub const KEM_PUBLIC_LEN: usize = PUBLIC_LEN;
/// ML-KEM-768 ciphertext length.
pub const KEM_CIPHERTEXT_LEN: usize = CIPHERTEXT_LEN;
/// The most entries a last-resort prekey's replay record holds (section 11).
pub const MAX_REPLAY_RECORD: usize = 10_000;
/// The most last-resort ML-KEM prekeys, and Curve25519 fallback keys, a
/// device holds at once (section 11).
pub const MAX_REUSABLE_KEYS: usize = 2;

// ---- errors --------------------------------------------------------------------

/// Why a handshake step refused. Every variant is a refusal: no session is
/// made and nothing is spent. The detail is for local diagnosis only; a
/// responder MUST NOT tell the sender which step failed (section 10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The input is not the object the step expects (bad JSON, a missing or
    /// mistyped member, an undecodable key).
    Malformed(&'static str),
    /// 6.1: the device object names another user.
    WrongUser,
    /// 6.1: the device object names another device.
    WrongDevice,
    /// 6.2: the device does not list [`ALGORITHM`]; there is no fallback.
    AlgorithmNotOffered,
    /// 6.4 to 6.6: a signature is missing, malformed, or by another key.
    BadSignature(&'static str),
    /// 6.7: the prekey object's algorithm, user, device or id differs.
    PrekeyFieldMismatch(&'static str),
    /// 6.8: the encapsulation key has the wrong length or fails the FIPS 203
    /// section 7.2 check.
    InvalidKemKey,
    /// 6.9 / 9.7: an X25519 agreement gave the all-zero result.
    NonContributory,
    /// 9.2: the pre-key message's identity key is not the device's.
    IdentityMismatch,
    /// 9.6: the account does not hold the one-time (or fallback) key.
    UnknownOneTimeKey,
    /// 9.4: no prekey secret is held under this id.
    UnknownKemPrekey,
    /// 9.3: the ciphertext is not 1,088 bytes.
    BadKemCiphertextLength,
    /// 9.5: this exchange was already accepted under the last-resort prekey.
    Replay,
    /// Section 11: the last-resort prekey's replay record is full; the
    /// prekey accepts no further exchange and must be replaced.
    ReplayRecordFull,
    /// 9.10: the first message did not decrypt (its tag failed).
    FirstMessage,
    /// The objects passed together were verified against different devices.
    ObjectsFromDifferentDevices,
    /// A field behind `LP` is 65,536 bytes or longer (section 2).
    FieldTooLong,
    /// Section 9: the event's algorithm is not [`ALGORITHM`]; not processed.
    WrongAlgorithm,
    /// Section 9: a pre-key message arrived without [`KEM_CONTENT_FIELD`].
    MissingKem,
    /// The system's random source failed.
    Random,
    /// A pickle names a format version this build does not read.
    UnknownPickleVersion(u32),
    /// The prekey store and the account do not belong together (a store
    /// made for another account, by identity key), or replay entries stored
    /// separately do not match the store's pickle. Nothing was changed.
    Inconsistent(&'static str),
    /// The account's fallback keys were changed behind the prekey store's
    /// back ([`PrekeyStore::needs_retirement`]): only
    /// [`PrekeyStore::retire_after_restore`] rotates in this state. Nothing
    /// was changed.
    NeedsRetirement,
    /// [`PreparedInbound`] or [`PreparedBatch`]: the account or the prekey
    /// store is not the state, or the store not the value in memory, the
    /// write was prepared from (another exchange committed, keys were
    /// generated, the store was reloaded). Nothing was changed, and the
    /// prepared value is returned.
    Stale,
    /// [`PreparedBatch::add`]: the message was refused as already accepted
    /// (it would otherwise be [`Error::Replay`], [`Error::UnknownKemPrekey`]
    /// or [`Error::UnknownOneTimeKey`]), and its session id is that of an
    /// exchange already in this batch: a later message of a session this
    /// batch is accepting (or another copy of its first message). It is not
    /// a new exchange; hold it until the batch is committed, then decrypt
    /// it on that session (README, "Later messages on a session accepted
    /// in the same batch"). Nothing was changed.
    SessionPendingInBatch {
        /// The session id of the batch's entry it belongs to.
        session_id: String,
    },
    /// A time past [`MAX_TIME`] was given. Nothing was changed.
    TimeOutOfRange,
    /// A store counter would pass [`MAX_COUNTER`]. Nothing was changed.
    Exhausted,
    /// [`maintenance::retire`]: a key made earlier (here or on the account)
    /// is not yet published, so an upload may be in flight, and a new pair
    /// made now could be marked published by its response without having
    /// been sent. Upload first. Nothing was changed.
    WaitingForUpload,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

// ---- signed objects ------------------------------------------------------------

/// Matrix canonical JSON of an object, without `signatures` and `unsigned`.
pub fn signing_bytes(object: &Value) -> Result<String, Error> {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String((*k).clone()).to_string());
                    out.push(':');
                    write(&m[*k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut copy = object
        .as_object()
        .ok_or(Error::Malformed("not an object"))?
        .clone();
    copy.remove("signatures");
    copy.remove("unsigned");
    let mut out = String::new();
    write(&Value::Object(copy), &mut out);
    Ok(out)
}

/// Signs `object` as Matrix signs JSON, with the account's Ed25519 key, at
/// `signatures[user_id]["ed25519:" + device_id]`.
pub fn sign_object(
    account: &Account,
    user_id: &str,
    device_id: &str,
    mut object: Value,
) -> Result<Value, Error> {
    let sig = account.sign(signing_bytes(&object)?).to_base64();
    let slot = object
        .as_object_mut()
        .ok_or(Error::Malformed("not an object"))?;
    slot.remove("signatures");
    slot.insert(
        "signatures".to_owned(),
        json!({ user_id: { format!("ed25519:{device_id}"): sig } }),
    );
    Ok(object)
}

fn parse_object(json: &str, what: &'static str) -> Result<Value, Error> {
    let v: Value = serde_json::from_str(json).map_err(|_| Error::Malformed(what))?;
    if !v.is_object() {
        return Err(Error::Malformed(what));
    }
    Ok(v)
}

fn str_field<'a>(v: &'a Value, name: &str) -> Result<&'a str, Error> {
    v.get(name)
        .and_then(Value::as_str)
        .ok_or(Error::Malformed("a required string member is missing"))
}

/// `fallback`, if present, is a boolean (6.5 and 6.7).
fn fallback_flag(v: &Value) -> Result<bool, Error> {
    match v.get("fallback") {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(Error::Malformed("fallback")),
    }
}

fn check_signature(
    object: &Value,
    user_id: &str,
    device_id: &str,
    key: &Ed25519PublicKey,
    what: &'static str,
) -> Result<(), Error> {
    let sig = object
        .get("signatures")
        .and_then(|s| s.get(user_id))
        .and_then(|s| s.get(format!("ed25519:{device_id}")))
        .and_then(Value::as_str)
        .ok_or(Error::BadSignature(what))?;
    let sig = Ed25519Signature::from_base64(sig).map_err(|_| Error::BadSignature(what))?;
    key.verify(signing_bytes(object)?.as_bytes(), &sig)
        .map_err(|_| Error::BadSignature(what))
}

/// A device whose signed device object is coherent (6.1 to 6.4): it names
/// the user and device the caller expects, lists [`ALGORITHM`], carries both
/// keys, and is signed by the Ed25519 key it carries.
///
/// Whether that Ed25519 key is the right one for the person (cross-signing,
/// verification, pinning: section 1) is the caller's device store's
/// decision; the caller passes only objects its store holds. No constructor
/// takes bare keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDevice {
    user_id: String,
    device_id: String,
    curve25519: Curve25519PublicKey,
    ed25519: Ed25519PublicKey,
}

impl VerifiedDevice {
    /// Runs 6.1 to 6.4 on a device object.
    pub fn from_signed_json(
        json: &str,
        expected_user: &str,
        expected_device: &str,
    ) -> Result<Self, Error> {
        let v = parse_object(json, "device keys")?;
        // 6.1
        if str_field(&v, "user_id")? != expected_user {
            return Err(Error::WrongUser);
        }
        if str_field(&v, "device_id")? != expected_device {
            return Err(Error::WrongDevice);
        }
        // 6.2: no fallback to any other algorithm.
        let offered = v
            .get("algorithms")
            .and_then(Value::as_array)
            .ok_or(Error::Malformed("algorithms"))?;
        if !offered.iter().any(|a| a.as_str() == Some(ALGORITHM)) {
            return Err(Error::AlgorithmNotOffered);
        }
        // 6.3
        let keys = v.get("keys").ok_or(Error::Malformed("keys"))?;
        let ed =
            Ed25519PublicKey::from_base64(str_field(keys, &format!("ed25519:{expected_device}"))?)
                .map_err(|_| Error::Malformed("ed25519 key"))?;
        let curve = Curve25519PublicKey::from_base64(str_field(
            keys,
            &format!("curve25519:{expected_device}"),
        )?)
        .map_err(|_| Error::Malformed("curve25519 key"))?;
        // 6.4
        check_signature(&v, expected_user, expected_device, &ed, "device keys")?;
        Ok(Self {
            user_id: expected_user.to_owned(),
            device_id: expected_device.to_owned(),
            curve25519: curve,
            ed25519: ed,
        })
    }
    /// The device's user id.
    pub fn user_id(&self) -> &str {
        &self.user_id
    }
    /// The device's id.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }
    /// `IK`, the device's Curve25519 identity key.
    pub fn curve25519(&self) -> Curve25519PublicKey {
        self.curve25519
    }
    /// `SK`, the device's Ed25519 signing key.
    pub fn ed25519(&self) -> Ed25519PublicKey {
        self.ed25519
    }
    fn party(&self) -> Party<'_> {
        Party {
            user_id: &self.user_id,
            device_id: &self.device_id,
            curve25519: self.curve25519.as_bytes(),
            ed25519: self.ed25519.as_bytes(),
        }
    }
}

/// A Curve25519 one-time or fallback key whose signature by the device's
/// Ed25519 key has been checked (6.5). `fallback` is read from the signed
/// object: a home cannot remove it without breaking the signature.
#[derive(Debug, Clone)]
pub struct CurveOneTimeKey {
    key: Curve25519PublicKey,
    fallback: bool,
    device: VerifiedDevice,
}

impl CurveOneTimeKey {
    /// Runs 6.5 on a claimed `signed_curve25519` object.
    pub fn from_signed_json(json: &str, device: &VerifiedDevice) -> Result<Self, Error> {
        let v = parse_object(json, "one-time key")?;
        check_signature(
            &v,
            &device.user_id,
            &device.device_id,
            &device.ed25519,
            "one-time key",
        )?;
        let fallback = fallback_flag(&v)?;
        let key = Curve25519PublicKey::from_base64(str_field(&v, "key")?)
            .map_err(|_| Error::Malformed("one-time key"))?;
        Ok(Self {
            key,
            fallback,
            device: device.clone(),
        })
    }
    /// `FB`: whether the signed object marks this as the fallback key.
    pub fn is_fallback(&self) -> bool {
        self.fallback
    }
    /// `OTK_B`.
    pub fn key(&self) -> Curve25519PublicKey {
        self.key
    }
}

/// An ML-KEM-768 prekey whose signed object names its own key algorithm,
/// user, device and key id (6.7), is signed by the device's Ed25519 key
/// (6.6), and whose key passed the FIPS 203 section 7.2 check (6.8).
pub struct KemPrekey<K: Kem = DefaultKem> {
    key_id: String,
    public: Box<[u8; PUBLIC_LEN]>,
    last_resort: bool,
    device: VerifiedDevice,
    kem: PhantomData<K>,
}

impl<K: Kem> fmt::Debug for KemPrekey<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KemPrekey")
            .field("key_id", &self.key_id)
            .field("last_resort", &self.last_resort)
            .finish_non_exhaustive()
    }
}

impl KemPrekey<DefaultKem> {
    /// Runs 6.6 to 6.8 on a claimed prekey object returned under `key_id`.
    pub fn from_signed_json(
        json: &str,
        key_id: &str,
        device: &VerifiedDevice,
    ) -> Result<Self, Error> {
        Self::from_signed_json_with(json, key_id, device)
    }
}

impl<K: Kem> KemPrekey<K> {
    /// [`KemPrekey::from_signed_json`] with a chosen KEM implementation.
    pub fn from_signed_json_with(
        json: &str,
        key_id: &str,
        device: &VerifiedDevice,
    ) -> Result<Self, Error> {
        let v = parse_object(json, "kem prekey")?;
        // 6.6
        check_signature(
            &v,
            &device.user_id,
            &device.device_id,
            &device.ed25519,
            "kem prekey",
        )?;
        // 6.7
        if str_field(&v, "algorithm")? != KEM_KEY_ALGORITHM {
            return Err(Error::PrekeyFieldMismatch("algorithm"));
        }
        if str_field(&v, "user_id")? != device.user_id {
            return Err(Error::PrekeyFieldMismatch("user_id"));
        }
        if str_field(&v, "device_id")? != device.device_id {
            return Err(Error::PrekeyFieldMismatch("device_id"));
        }
        if str_field(&v, "key_id")? != key_id {
            return Err(Error::PrekeyFieldMismatch("key_id"));
        }
        let last_resort = fallback_flag(&v)?;
        // 6.8
        let decoded = vodozemac::base64_decode(str_field(&v, "key")?)
            .map_err(|_| Error::Malformed("kem key"))?;
        if decoded.len() != PUBLIC_LEN || !K::check_public(&decoded) {
            return Err(Error::InvalidKemKey);
        }
        let mut public = Box::new([0u8; PUBLIC_LEN]);
        public.copy_from_slice(&decoded);
        Ok(Self {
            key_id: key_id.to_owned(),
            public,
            last_resort,
            device: device.clone(),
            kem: PhantomData,
        })
    }
    /// `LR`: whether the signed object marks this as a last-resort prekey.
    pub fn is_last_resort(&self) -> bool {
        self.last_resort
    }
    /// The prekey id `kid`.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }
}

// ---- what a session is made from ------------------------------------------------

/// Which side of the exchange this device was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Party A: claimed the keys and sent the first message.
    Initiator,
    /// Party B: published the keys and accepted the first message.
    Responder,
}

/// The record stored with every session of this protocol (section 13). A
/// stored session without one is not a session of this protocol and is never
/// used. Public values only.
///
/// Its stored form ([`SessionRecord::to_json`], and the same through serde)
/// is a JSON object of exactly these members, keys as base64, with
/// `kem_ciphertext` present only while it is held. The `algorithm` member is
/// its version: a record naming any other algorithm is refused when read, as
/// is any unknown member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    /// Always [`ALGORITHM`].
    pub algorithm: &'static str,
    /// This device's role.
    pub role: Role,
    /// The ML-KEM prekey id `kid`.
    pub kem_key_id: String,
    /// `LR`.
    pub kem_last_resort: bool,
    /// `FB`.
    pub one_time_fallback: bool,
    /// The peer's user id.
    pub peer_user_id: String,
    /// The peer's device id.
    pub peer_device_id: String,
    /// The peer's `IK`.
    pub peer_curve25519: Curve25519PublicKey,
    /// The peer's `SK`.
    pub peer_ed25519: Ed25519PublicKey,
    /// `CT`, on the initiator's side until the session has decrypted a reply:
    /// it goes with every pre-key message (section 8), across restarts.
    /// [`event::encrypt`] forgets it once the session is no longer sending
    /// pre-key messages ([`SessionRecord::forget_kem_ciphertext_if_answered`]).
    /// Always `None` on the responder's side. A public value, stored with the
    /// session.
    pub kem_ciphertext: Option<Vec<u8>>,
}

impl SessionRecord {
    fn new(role: Role, kem_key_id: &str, lr: bool, fb: bool, peer: &VerifiedDevice) -> Self {
        Self {
            kem_ciphertext: None,
            algorithm: ALGORITHM,
            role,
            kem_key_id: kem_key_id.to_owned(),
            kem_last_resort: lr,
            one_time_fallback: fb,
            peer_user_id: peer.user_id.clone(),
            peer_device_id: peer.device_id.clone(),
            peer_curve25519: peer.curve25519,
            peer_ed25519: peer.ed25519,
        }
    }
    /// Forgets [`SessionRecord::kem_ciphertext`] once `session` has decrypted
    /// a message from the peer: from then on it sends normal messages only,
    /// which never carry `x.kem`. Returns whether it was forgotten now.
    pub fn forget_kem_ciphertext_if_answered(&mut self, session: &Session) -> bool {
        session.has_received_message() && self.kem_ciphertext.take().is_some()
    }

    /// Whether [`event::encrypt`] can send on `session` with this record: not
    /// on an initiator's session that still sends pre-key messages (it has
    /// decrypted no reply) and has lost `CT`, which only corrupt or foreign
    /// state can show. Such a session is to be replaced, not used.
    pub fn can_send(&self, session: &Session) -> bool {
        self.role != Role::Initiator
            || self.kem_ciphertext.is_some()
            || session.has_received_message()
    }

    /// The record as JSON, for storage beside the session's pickle.
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "algorithm": self.algorithm,
            "role": match self.role { Role::Initiator => "initiator", Role::Responder => "responder" },
            "kem_key_id": self.kem_key_id,
            "kem_last_resort": self.kem_last_resort,
            "one_time_fallback": self.one_time_fallback,
            "peer_user_id": self.peer_user_id,
            "peer_device_id": self.peer_device_id,
            "peer_curve25519": self.peer_curve25519.to_base64(),
            "peer_ed25519": self.peer_ed25519.to_base64(),
        });
        if let Some(ct) = &self.kem_ciphertext {
            v["kem_ciphertext"] = vodozemac::base64_encode(ct).into();
        }
        v
    }

    /// Reads a stored record. A record of another algorithm is
    /// [`Error::WrongAlgorithm`]; a missing, mistyped or unknown member, or an
    /// undecodable key, is [`Error::Malformed`].
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        if value.get("algorithm").and_then(Value::as_str) != Some(ALGORITHM) {
            return Err(Error::WrongAlgorithm);
        }
        Self::deserialize(value).map_err(|_| Error::Malformed("session record"))
    }
}

/// The stored form of a [`SessionRecord`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordForm {
    algorithm: String,
    role: Role,
    kem_key_id: String,
    kem_last_resort: bool,
    one_time_fallback: bool,
    peer_user_id: String,
    peer_device_id: String,
    peer_curve25519: String,
    peer_ed25519: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kem_ciphertext: Option<String>,
}

impl Serialize for SessionRecord {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        RecordForm {
            algorithm: self.algorithm.to_owned(),
            role: self.role,
            kem_key_id: self.kem_key_id.clone(),
            kem_last_resort: self.kem_last_resort,
            one_time_fallback: self.one_time_fallback,
            peer_user_id: self.peer_user_id.clone(),
            peer_device_id: self.peer_device_id.clone(),
            peer_curve25519: self.peer_curve25519.to_base64(),
            peer_ed25519: self.peer_ed25519.to_base64(),
            kem_ciphertext: self.kem_ciphertext.as_deref().map(vodozemac::base64_encode),
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for SessionRecord {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let f = RecordForm::deserialize(d)?;
        if f.algorithm != ALGORITHM {
            return Err(D::Error::custom("a session record of another algorithm"));
        }
        if f.kem_key_id.len() >= 1 << 16 {
            return Err(D::Error::custom("kem_key_id too long"));
        }
        // Only an initiator holds `CT`, and only one of the right length.
        let kem_ciphertext = match f.kem_ciphertext {
            Some(_) if f.role != Role::Initiator => {
                return Err(D::Error::custom("kem_ciphertext on a responder's record"));
            }
            Some(ct) => match vodozemac::base64_decode(ct) {
                Ok(ct) if ct.len() == KEM_CIPHERTEXT_LEN => Some(ct),
                _ => return Err(D::Error::custom("kem_ciphertext")),
            },
            None => None,
        };
        Ok(Self {
            kem_ciphertext,
            algorithm: ALGORITHM,
            role: f.role,
            kem_key_id: f.kem_key_id,
            kem_last_resort: f.kem_last_resort,
            one_time_fallback: f.one_time_fallback,
            peer_user_id: f.peer_user_id,
            peer_device_id: f.peer_device_id,
            peer_curve25519: Curve25519PublicKey::from_base64(&f.peer_curve25519)
                .map_err(D::Error::custom)?,
            peer_ed25519: Ed25519PublicKey::from_base64(&f.peer_ed25519)
                .map_err(D::Error::custom)?,
        })
    }
}

/// The initiator's result: a session to send with, and what must accompany
/// every pre-key message of it (section 8).
pub struct Outbound {
    /// The Olm session. Its first messages are pre-key messages.
    pub session: Session,
    /// The record to store with it. It holds `CT` too
    /// ([`SessionRecord::kem_ciphertext`]) until a reply is decrypted.
    pub record: SessionRecord,
    /// `CT`, sent in [`KEM_CONTENT_FIELD`] (the same as the record's).
    pub kem_ciphertext: Vec<u8>,
}

impl fmt::Debug for Outbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outbound")
            .field("session_id", &self.session.session_id())
            .field("record", &self.record)
            .finish_non_exhaustive()
    }
}

/// The responder's result, after [`PreparedInbound::commit`]: the session,
/// its record, and the decrypted first message.
pub struct Inbound {
    /// The Olm session.
    pub session: Session,
    /// The record stored with it.
    pub record: SessionRecord,
    /// The decrypted first message.
    pub plaintext: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for Inbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inbound")
            .field("session_id", &self.session.session_id())
            .field("record", &self.record)
            .finish_non_exhaustive()
    }
}

fn session_config() -> SessionConfig {
    // Olm v2: message version 4, the full 32-byte HMAC-SHA-256 tag (section 2).
    SessionConfig::version_2()
}

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, Error> {
    let mut out = Zeroizing::new([0u8; N]);
    getrandom::fill(out.as_mut()).map_err(|_| Error::Random)?;
    Ok(out)
}

/// Where the initiator's randomness comes from: the system, or (in the
/// known-answer build's end-to-end vector check only) fixed values.
pub(crate) trait Randomness {
    /// `EK_A`'s secret half.
    fn base_key(&mut self) -> Result<Curve25519SecretKey, Error>;
    /// ML-KEM encapsulation randomness `m`.
    fn kem_m(&mut self) -> Result<Zeroizing<[u8; 32]>, Error>;
    /// The seed of the initiator's first ratchet key.
    fn ratchet(&mut self) -> Result<Zeroizing<[u8; 32]>, Error>;
}

struct SystemRandomness;

impl Randomness for SystemRandomness {
    fn base_key(&mut self) -> Result<Curve25519SecretKey, Error> {
        Ok(Curve25519SecretKey::new())
    }
    fn kem_m(&mut self) -> Result<Zeroizing<[u8; 32]>, Error> {
        random::<32>()
    }
    fn ratchet(&mut self) -> Result<Zeroizing<[u8; 32]>, Error> {
        random::<32>()
    }
}

/// This device's side of an exchange, as the derivation binds it.
pub(crate) struct Local<'a> {
    pub(crate) user_id: &'a str,
    pub(crate) device_id: &'a str,
    pub(crate) identity: &'a Curve25519SecretKey,
    pub(crate) identity_public: Curve25519PublicKey,
    /// `SK`. Read from the account, except in the known-answer end-to-end
    /// check, whose vectors carry Ed25519 values with no secret behind them.
    pub(crate) ed25519: [u8; 32],
}

impl<'a> Local<'a> {
    fn of(account: &'a Account, user_id: &'a str, device_id: &'a str) -> Self {
        Self {
            user_id,
            device_id,
            identity: account.curve25519_secret_key(),
            identity_public: account.curve25519_key(),
            ed25519: *account.ed25519_key().as_bytes(),
        }
    }
    fn party(&self) -> Party<'_> {
        Party {
            user_id: self.user_id,
            device_id: self.device_id,
            curve25519: self.identity_public.as_bytes(),
            ed25519: &self.ed25519,
        }
    }
}

/// What the initiator's side of the derivation needs about the responder's
/// two claimed keys.
pub(crate) struct Claimed<'a> {
    pub(crate) one_time_key: Curve25519PublicKey,
    pub(crate) one_time_fallback: bool,
    pub(crate) kem_key_id: &'a str,
    pub(crate) kem_last_resort: bool,
    pub(crate) kem_public: &'a [u8],
}

/// Section 6, steps 9 to 12, on values already checked by steps 1 to 8.
pub(crate) fn outbound_core<K: Kem>(
    local: &Local<'_>,
    responder: Party<'_>,
    claimed: &Claimed<'_>,
    rng: &mut impl Randomness,
) -> Result<(Session, Box<[u8; CIPHERTEXT_LEN]>), Error> {
    // 6.9
    let base = rng.base_key()?;
    let base_public = Curve25519PublicKey::from(&base);
    let responder_identity = Curve25519PublicKey::from_bytes(*responder.curve25519);
    let dh1 = local
        .identity
        .diffie_hellman(&claimed.one_time_key)
        .ok_or(Error::NonContributory)?;
    let dh2 = base
        .diffie_hellman(&responder_identity)
        .ok_or(Error::NonContributory)?;
    let dh3 = base
        .diffie_hellman(&claimed.one_time_key)
        .ok_or(Error::NonContributory)?;
    // 6.10
    let m = rng.kem_m()?;
    let (ct, ss) = K::encapsulate(claimed.kem_public, &m).ok_or(Error::InvalidKemKey)?;
    drop(m);
    // 6.11
    let ctx = Transcript {
        initiator: local.party(),
        responder,
        base_key: base_public.as_bytes(),
        one_time_key: claimed.one_time_key.as_bytes(),
        one_time_fallback: claimed.one_time_fallback,
        kem_key_id: claimed.kem_key_id,
        kem_last_resort: claimed.kem_last_resort,
        kem_public: claimed.kem_public,
        kem_ciphertext: ct.as_slice(),
    }
    .context()?;
    let keys = schedule(dh1.as_bytes(), dh2.as_bytes(), dh3.as_bytes(), &ss, &ctx);
    drop((dh1, dh2, dh3, ss));
    // 6.12
    let ratchet = rng.ratchet()?;
    let session_keys = SessionKeys {
        identity_key: local.identity_public,
        base_key: base_public,
        one_time_key: claimed.one_time_key,
    };
    let session = Session::from_root_key_material(
        session_config(),
        session_keys,
        &keys.root,
        &keys.chain,
        &ratchet,
    );
    Ok((session, ct))
}

/// The initiator (section 6, steps 9 to 12). Steps 1 to 8 ran when the three
/// objects were made; they must all have been verified against `device`.
pub fn create_outbound<K: Kem>(
    account: &Account,
    local_user: &str,
    local_device: &str,
    device: &VerifiedDevice,
    one_time_key: &CurveOneTimeKey,
    kem: &KemPrekey<K>,
) -> Result<Outbound, Error> {
    create_outbound_using(
        account,
        local_user,
        local_device,
        device,
        one_time_key,
        kem,
        &mut SystemRandomness,
    )
}

/// [`create_outbound`] with its randomness supplied: the system's in every
/// shipped path, fixed values in the known-answer build's wrapper vectors.
pub(crate) fn create_outbound_using<K: Kem>(
    account: &Account,
    local_user: &str,
    local_device: &str,
    device: &VerifiedDevice,
    one_time_key: &CurveOneTimeKey,
    kem: &KemPrekey<K>,
    rng: &mut impl Randomness,
) -> Result<Outbound, Error> {
    if one_time_key.device != *device || kem.device != *device {
        return Err(Error::ObjectsFromDifferentDevices);
    }
    let (session, ct) = outbound_core::<K>(
        &Local::of(account, local_user, local_device),
        device.party(),
        &Claimed {
            one_time_key: one_time_key.key,
            one_time_fallback: one_time_key.fallback,
            kem_key_id: &kem.key_id,
            kem_last_resort: kem.last_resort,
            kem_public: kem.public.as_slice(),
        },
        rng,
    )?;
    let mut record = SessionRecord::new(
        Role::Initiator,
        &kem.key_id,
        kem.last_resort,
        one_time_key.fallback,
        device,
    );
    record.kem_ciphertext = Some(ct.to_vec());
    Ok(Outbound {
        session,
        record,
        kem_ciphertext: ct.to_vec(),
    })
}

// ---- the responder ------------------------------------------------------------------

fn replay_tag(base_key: &Curve25519PublicKey, ciphertext: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(base_key.as_bytes())
        .chain_update(ciphertext)
        .finalize()
        .into()
}

/// Exactly what an accepted first message changes (step 9.11): one-time keys
/// spent, a seed erased or a replay entry added, and the reusable pair
/// marked used. For the caller's log and for a caller that stores the
/// account, the prekeys and the replay entries as separate rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundChanges {
    /// The Curve25519 one-time key removed from the account (`FB` = 0).
    pub removed_one_time_key: Option<Curve25519PublicKey>,
    /// The one-time ML-KEM prekey whose seed is erased (`LR` = 0).
    pub erased_kem_prekey: Option<String>,
    /// The entry added to the last-resort prekey's replay record (`LR` = 1).
    pub replay_entry: Option<ReplayEntry>,
    /// The exchange used a key of the current reusable pair, which is now
    /// marked used and due for rotation.
    pub reusable_keys_used: bool,
}

/// What the responder's steps 9.2 to 9.10 computed. Nothing is changed.
pub(crate) struct InboundCore {
    pub(crate) session: Session,
    pub(crate) plaintext: Zeroizing<Vec<u8>>,
    pub(crate) kem_last_resort: bool,
    pub(crate) one_time_fallback: bool,
    pub(crate) one_time_key: Curve25519PublicKey,
    pub(crate) kem_made: u64,
    pub(crate) tag: [u8; 32],
}

/// Section 9, steps 2 to 10: `account` and `store` are only read. Every
/// check runs before the tag.
#[allow(clippy::too_many_arguments)]
pub(crate) fn inbound_core<K: Kem>(
    account: &Account,
    local_ed25519: [u8; 32],
    local_user: &str,
    local_device: &str,
    store: &PrekeyStore<K>,
    initiator: Party<'_>,
    pre_key: &PreKeyMessage,
    kem_key_id: &str,
    kem_ciphertext: &[u8],
) -> Result<InboundCore, Error> {
    // 9.2
    if pre_key.identity_key().as_bytes() != initiator.curve25519 {
        return Err(Error::IdentityMismatch);
    }
    // 9.3
    let ct: &[u8; CIPHERTEXT_LEN] = kem_ciphertext
        .try_into()
        .map_err(|_| Error::BadKemCiphertextLength)?;
    // 9.4: LR from the responder's own record, never from the message.
    let secret = store
        .secrets
        .get(kem_key_id)
        .ok_or(Error::UnknownKemPrekey)?;
    let last_resort = secret.reusable.is_some();
    // 9.5
    let tag = replay_tag(&pre_key.base_key(), ct);
    if let Some(r) = &secret.reusable {
        if r.seen.contains(&tag) {
            return Err(Error::Replay);
        }
        if r.seen.len() >= MAX_REPLAY_RECORD {
            return Err(Error::ReplayRecordFull);
        }
    }
    // 9.6: FB from the responder's own account, never from the message. The
    // account keeps one-time keys and fallback keys apart: removing the key
    // from a copy of the account succeeds only for a one-time key, so a key
    // the account holds that does not come out is a fallback key.
    let one_time_public = pre_key.one_time_key();
    let one_time = account
        .find_one_time_key(&one_time_public)
        .ok_or(Error::UnknownOneTimeKey)?;
    let one_time_fallback = one_time_fallback(account, &one_time_public);
    // 9.7
    let dh1 = one_time
        .diffie_hellman(&pre_key.identity_key())
        .ok_or(Error::NonContributory)?;
    let dh2 = account
        .curve25519_secret_key()
        .diffie_hellman(&pre_key.base_key())
        .ok_or(Error::NonContributory)?;
    let dh3 = one_time
        .diffie_hellman(&pre_key.base_key())
        .ok_or(Error::NonContributory)?;
    // 9.8: PQPK_B recomputed from the seed, never taken from the message.
    let ss = K::decapsulate(&secret.seed, ct);
    let kem_public = K::public_from_seed(&secret.seed);
    // 9.9
    let ik_b = account.curve25519_key();
    let ctx = Transcript {
        initiator,
        responder: Party {
            user_id: local_user,
            device_id: local_device,
            curve25519: ik_b.as_bytes(),
            ed25519: &local_ed25519,
        },
        base_key: pre_key.base_key().as_bytes(),
        one_time_key: one_time_public.as_bytes(),
        one_time_fallback,
        kem_key_id,
        kem_last_resort: last_resort,
        kem_public: kem_public.as_slice(),
        kem_ciphertext: ct,
    }
    .context()?;
    let keys = schedule(dh1.as_bytes(), dh2.as_bytes(), dh3.as_bytes(), &ss, &ctx);
    drop((dh1, dh2, dh3, ss));
    // 9.10
    let mut session = Session::from_root_key_material_inbound(
        session_config(),
        pre_key.session_keys(),
        &keys.root,
        &keys.chain,
        pre_key.message().ratchet_key(),
    );
    drop(keys);
    let plaintext = Zeroizing::new(
        session
            .decrypt(&OlmMessage::PreKey(pre_key.clone()))
            .map_err(|_| Error::FirstMessage)?,
    );
    Ok(InboundCore {
        session,
        plaintext,
        kem_last_resort: last_resort,
        one_time_fallback,
        one_time_key: one_time_public,
        kem_made: secret.made,
        tag,
    })
}

/// `FB` for a key the account holds: whether it is a fallback key, read by
/// removing it from a copy of the account (only a one-time key comes out).
fn one_time_fallback(account: &Account, key: &Curve25519PublicKey) -> bool {
    copy_account(account).remove_one_time_key(*key).is_none()
}

/// An accepted first message whose tag verified (steps 9.2 to 9.10), with
/// nothing changed or committed: the session and record, the plaintext held
/// back, and what step 11 must change. It exposes nothing to persist; that
/// comes from [`PendingInbound::prepare`], against the state the caller is
/// about to write. Dropping it spends nothing.
pub struct PendingInbound<K: Kem = DefaultKem> {
    identity: Curve25519PublicKey,
    one_time_key: Curve25519PublicKey,
    one_time_fallback: bool,
    kem_key_id: String,
    kem_made: u64,
    last_resort: bool,
    tag: [u8; 32],
    session: Session,
    record: SessionRecord,
    plaintext: Zeroizing<Vec<u8>>,
    kem: PhantomData<K>,
}

impl<K: Kem> fmt::Debug for PendingInbound<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingInbound")
            .field("session_id", &self.session.session_id())
            .field("record", &self.record)
            .finish_non_exhaustive()
    }
}

impl<K: Kem> PendingInbound<K> {
    /// The record to store with the session.
    pub fn record(&self) -> &SessionRecord {
        &self.record
    }
    /// The new session's id.
    pub fn session_id(&self) -> String {
        self.session.session_id()
    }

    /// Step 11 against the caller's current state, as a write of its own: a
    /// [`PreparedBatch`] of this one exchange ([`PreparedInbound`]).
    ///
    /// The checks are those of steps 9.2 to 9.6 that depend on the state,
    /// rerun: `account` is the store's and the one this exchange was read
    /// from; the prekey is still held, as the same kind; for a last-resort
    /// prekey, this exchange is not in its replay record and the record is
    /// not full; the account still holds the one-time key, as the same kind.
    /// So a pending exchange prepared again after another exchange committed
    /// gives the right result: success for a different exchange, and
    /// [`Error::Replay`], [`Error::UnknownKemPrekey`] or
    /// [`Error::UnknownOneTimeKey`] for the same one accepted already.
    ///
    /// On refusal the pending value comes back with the error, unchanged.
    #[allow(clippy::result_large_err)]
    pub fn prepare(
        self,
        account: &Account,
        store: &PrekeyStore<K>,
    ) -> Result<PreparedInbound<K>, (Error, Self)> {
        let mut state = match WriteState::new(account, store) {
            Ok(state) => state,
            Err(e) => return Err((e, self)),
        };
        match state.fold(store, &self) {
            Ok(changes) => Ok(PreparedInbound {
                state,
                entry: BatchEntry {
                    pending: self,
                    changes,
                },
            }),
            Err(e) => Err((e, self)),
        }
    }
}

/// What a write is made of, apart from its exchanges: the state it was
/// prepared from, the account after the exchanges, and the store's delta.
struct WriteState<K: Kem> {
    identity: Curve25519PublicKey,
    base_generation: u64,
    base_unwritten: u64,
    base_instance: u64,
    account_digest: [u8; 32],
    fallback_keys: FallbackKeys,
    current_last_resort: Option<String>,
    next_account: Account,
    delta: StoreDelta,
    kem: PhantomData<K>,
}

impl<K: Kem> WriteState<K> {
    fn new(account: &Account, store: &PrekeyStore<K>) -> Result<Self, Error> {
        let identity = account.curve25519_key();
        if store.identity_key() != identity {
            return Err(Error::Inconsistent("identity key"));
        }
        Ok(Self {
            identity,
            base_generation: store.generation(),
            base_unwritten: store.unwritten(),
            base_instance: store.instance(),
            account_digest: account_digest(account).ok_or(Error::Malformed("account pickle"))?,
            fallback_keys: fallback_keys(account)?,
            current_last_resort: store.current_last_resort_id().map(str::to_owned),
            next_account: copy_account(account),
            delta: StoreDelta::new(store.next_generation()?, *random::<16>()?),
            kem: PhantomData,
        })
    }

    /// `store` is the value in memory this write was prepared from, not
    /// changed since: the same instance (a reload of the same stored state
    /// is another), generation and count of changes.
    fn is_base(&self, store: &PrekeyStore<K>) -> bool {
        store.instance() == self.base_instance
            && store.generation() == self.base_generation
            && store.unwritten() == self.base_unwritten
            && store.identity_key() == self.identity
    }

    /// `account` is unchanged since the write was prepared, by digest (the
    /// account is vodozemac's and cannot be told apart from a reload).
    fn is_base_account(&self, account: &Account) -> bool {
        account_digest(account) == Some(self.account_digest)
    }

    fn is_current(&self, account: &Account, store: &PrekeyStore<K>) -> bool {
        self.is_base(store) && self.is_base_account(account)
    }

    fn account_pickle(&self, account: &Account) -> Result<AccountPickle, Error> {
        if !self.is_base_account(account) {
            return Err(Error::Stale);
        }
        Ok(self.next_account.pickle())
    }

    /// Steps 9.4 to 9.6 rerun for `p` against the state with this write's
    /// earlier exchanges folded in, then step 11 folded in. Nothing changes
    /// on refusal.
    fn fold(
        &mut self,
        store: &PrekeyStore<K>,
        p: &PendingInbound<K>,
    ) -> Result<InboundChanges, Error> {
        if p.identity != self.identity {
            return Err(Error::Inconsistent("identity key"));
        }
        if !self.is_base(store) {
            return Err(Error::Stale);
        }
        store.check_accept(
            &self.delta,
            &p.kem_key_id,
            p.kem_made,
            p.last_resort,
            &p.tag,
        )?;
        // 9.6 against the account after the earlier exchanges. Accepts only
        // remove one-time keys, so the fallback keys read at the start
        // still hold. A key does not change kind; refuse rather than guess.
        if self
            .next_account
            .find_one_time_key(&p.one_time_key)
            .is_none()
            || self.fallback_keys.contains(&p.one_time_key) != p.one_time_fallback
        {
            return Err(Error::UnknownOneTimeKey);
        }
        if !p.one_time_fallback
            && self
                .next_account
                .remove_one_time_key(p.one_time_key)
                .is_none()
        {
            // Held and not a fallback key, so it is a one-time key.
            return Err(Error::UnknownOneTimeKey);
        }
        let reusable_keys_used = (p.one_time_fallback
            && self.fallback_keys.current == Some(p.one_time_key))
            || (p.last_resort
                && self.current_last_resort.as_deref() == Some(p.kem_key_id.as_str()));
        store.fold_accept(&mut self.delta, &p.kem_key_id, &p.tag, reusable_keys_used);
        Ok(InboundChanges {
            removed_one_time_key: (!p.one_time_fallback).then_some(p.one_time_key),
            erased_kem_prekey: (!p.last_resort).then(|| p.kem_key_id.clone()),
            replay_entry: p.last_resort.then(|| ReplayEntry {
                kem_key_id: p.kem_key_id.clone(),
                tag: p.tag,
            }),
            reusable_keys_used,
        })
    }

    fn store_pickle(
        &self,
        store: &PrekeyStore<K>,
        inline_replay: bool,
    ) -> Result<PrekeyStorePickle, Error> {
        if !self.is_base(store) {
            return Err(Error::Stale);
        }
        Ok(store.pickle_with(Some(&self.delta), inline_replay))
    }

    fn device_pickle(
        &self,
        account: &Account,
        store: &PrekeyStore<K>,
        inline_replay: bool,
    ) -> Result<DevicePickle, Error> {
        Ok(DevicePickle::new(
            self.account_pickle(account)?,
            self.store_pickle(store, inline_replay)?,
        ))
    }

    /// The in-memory commit: `account` and `store` must be the state this
    /// was prepared from.
    #[allow(clippy::result_large_err)]
    fn commit(self, account: &mut Account, store: &mut PrekeyStore<K>) -> Result<(), Self> {
        if !self.is_current(account, store) {
            return Err(self);
        }
        *account = self.next_account;
        store.apply(self.delta);
        Ok(())
    }

    fn landed(&self, store: &PrekeyStore<K>) -> bool {
        store.identity_key() == self.identity && store.has_write(&self.delta.write_id)
    }
}

/// One accepted exchange of a write: its session, record and changes, and
/// its plaintext for the write's own transaction only.
pub struct BatchEntry<K: Kem = DefaultKem> {
    pending: PendingInbound<K>,
    changes: InboundChanges,
}

impl<K: Kem> fmt::Debug for BatchEntry<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchEntry")
            .field("session_id", &self.pending.session.session_id())
            .field("record", &self.pending.record)
            .field("changes", &self.changes)
            .finish_non_exhaustive()
    }
}

impl<K: Kem> BatchEntry<K> {
    /// The record to store with the session.
    pub fn record(&self) -> &SessionRecord {
        &self.pending.record
    }
    /// What the exchange changes.
    pub fn changes(&self) -> &InboundChanges {
        &self.changes
    }
    /// The new session's id.
    pub fn session_id(&self) -> String {
        self.pending.session.session_id()
    }
    /// The new session's pickle, to store with its record.
    pub fn session_pickle(&self) -> SessionPickle {
        self.pending.session.pickle()
    }
    /// The first message's plaintext, for the caller's storage transaction
    /// only, as a copy erased on drop.
    ///
    /// It exists so that what the first message carries (a room key) is
    /// stored in the same transaction as the spent keys: derive from it
    /// only state written in the same transaction as this write's pickles.
    /// It MUST NOT reach the application, and nothing may be done on it (no
    /// event emitted, no key shared, no reply sent) until that transaction
    /// committed and [`PreparedBatch::commit`] (or
    /// [`PreparedBatch::recover`]) returned the exchange. If the
    /// transaction fails, everything derived from it is discarded with the
    /// transaction. SPEC.md section 16, "The plaintext in the storage
    /// transaction", records this reading of section 9 for the audit.
    pub fn plaintext_for_durable_write(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.pending.plaintext.to_vec())
    }
    fn into_inbound(self) -> Inbound {
        let p = self.pending;
        Inbound {
            session: p.session,
            record: p.record,
            plaintext: p.plaintext,
        }
    }
}

/// The random id of one write ([`PreparedBatch::write_id`]). It names the
/// write and nothing else: no secret, no state.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WriteId([u8; 16]);

impl fmt::Debug for WriteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WriteId(..)")
    }
}

/// One write of the device's state: the account and the prekey store as
/// they are in memory, with any number of accepted first messages folded
/// in (step 11 of each), stored in one transaction under one
/// compare-and-swap. The only value that hands out state to write.
///
/// One sync can deliver several first messages, and a client saves once
/// per sync: [`PreparedBatch::add`] folds the exchanges one by one, each
/// checked against the state the earlier ones will leave (their spent
/// one-time keys, erased seeds and new replay entries). Two first messages
/// of one batch that repeat each other give one accept and one refusal; a
/// refused message spends nothing and leaves the batch as it was. With no
/// exchange at all, a batch is how any other change (new keys, a rotation,
/// publication) is written.
///
/// The caller's protocol (README, "Accepting first messages"), holding its
/// lock (section 9) throughout:
///
/// 1. [`PreparedBatch::new`] on the account and store, then
///    [`create_inbound`] and [`PreparedBatch::add`] for each first message
///    (a refusal of either spends nothing; carry on with the next);
/// 2. [`PreparedBatch::is_current`] immediately before writing; if false,
///    do not write ([`PreparedBatch::into_pending`], and start again);
/// 3. one transaction, which succeeds only if the stored generation is
///    [`PreparedBatch::base_generation`] and stores
///    [`PreparedBatch::generation`]: the account and store pickles, each
///    entry's session and record, the replay rows and deletions its
///    changes name, and the state derived from each entry's
///    [`BatchEntry::plaintext_for_durable_write`];
/// 4. after it committed, [`PreparedBatch::commit`]; only then is anything
///    released to the application.
pub struct PreparedBatch<K: Kem = DefaultKem> {
    state: WriteState<K>,
    entries: Vec<BatchEntry<K>>,
}

impl<K: Kem> fmt::Debug for PreparedBatch<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedBatch")
            .field("base_generation", &self.state.base_generation)
            .field("generation", &self.state.delta.generation)
            .field("entries", &self.entries)
            .finish_non_exhaustive()
    }
}

impl<K: Kem> PreparedBatch<K> {
    /// A write of `account` and `store` as they are now, with no exchange
    /// yet. Refused if the store is not the account's
    /// ([`Error::Inconsistent`]), if the generation would pass
    /// [`MAX_COUNTER`] ([`Error::Exhausted`]), or if randomness fails (the
    /// write's 16-byte id).
    pub fn new(account: &Account, store: &PrekeyStore<K>) -> Result<Self, Error> {
        Ok(Self {
            state: WriteState::new(account, store)?,
            entries: Vec::new(),
        })
    }

    /// Folds one accepted exchange into the write: checks it against
    /// `store` with the earlier exchanges of this write applied (the checks
    /// of [`PendingInbound::prepare`]), then adds its step 11. `store` must
    /// be the state the batch was made from ([`Error::Stale`] otherwise).
    /// On refusal the pending value comes back with the error, and the
    /// batch is unchanged.
    #[allow(clippy::result_large_err)]
    pub fn add(
        &mut self,
        store: &PrekeyStore<K>,
        pending: PendingInbound<K>,
    ) -> Result<&BatchEntry<K>, (Error, PendingInbound<K>)> {
        match self.state.fold(store, &pending) {
            Ok(changes) => {
                self.entries.push(BatchEntry { pending, changes });
                Ok(&self.entries[self.entries.len() - 1])
            }
            Err(Error::Replay | Error::UnknownKemPrekey | Error::UnknownOneTimeKey)
                if self.holds_session(&pending) =>
            {
                let session_id = pending.session.session_id();
                Err((Error::SessionPendingInBatch { session_id }, pending))
            }
            Err(e) => Err((e, pending)),
        }
    }

    /// Whether an entry of this batch has `pending`'s session id.
    fn holds_session(&self, pending: &PendingInbound<K>) -> bool {
        let id = pending.session.session_id();
        self.entries
            .iter()
            .any(|e| e.pending.session.session_id() == id)
    }

    /// The exchanges folded in, in the order added.
    pub fn entries(&self) -> &[BatchEntry<K>] {
        &self.entries
    }
    /// The stored generation the write must find (compare-and-swap): the
    /// store's [`PrekeyStore::generation`] when the batch was made.
    pub fn base_generation(&self) -> u64 {
        self.state.base_generation
    }
    /// The generation the write stores: one more than the base.
    pub fn generation(&self) -> u64 {
        self.state.delta.generation
    }
    /// The write's random id, which the stored state keeps among its last
    /// [`WRITE_HISTORY`] writes: kept by a caller that hands the batch to a
    /// write and cannot get it back, to ask a reloaded store
    /// ([`PrekeyStore::holds_write`]) whether the write landed, as
    /// [`PreparedBatch::recover`] does.
    pub fn write_id(&self) -> WriteId {
        WriteId(self.state.delta.write_id)
    }
    /// Whether `store` is the very value in memory this was made from (not
    /// a reload, however alike), with the same generation and no change
    /// since, and `account` is unchanged (by digest: an account cannot be
    /// told from an identical reload of it). The caller MUST check this
    /// immediately before writing and must not write if it is false.
    ///
    /// This sees only this process's memory. It does not protect the stored
    /// state from another process or another copy: that is the caller's
    /// lock and its compare-and-swap on the stored generation.
    pub fn is_current(&self, account: &Account, store: &PrekeyStore<K>) -> bool {
        self.state.is_current(account, store)
    }
    /// The account as it must be stored: as it was in memory when the
    /// batch was made, with each exchange's one-time key removed if its
    /// `FB` was 0. `account` must be unchanged since ([`Error::Stale`]
    /// otherwise: a key generated after the batch was made would be missing
    /// from this pickle).
    pub fn account_pickle(&self, account: &Account) -> Result<AccountPickle, Error> {
        self.state.account_pickle(account)
    }
    /// The prekey store as it must be stored, without its replay records:
    /// each last-resort prekey carries their count and digest. Bounded by
    /// the prekeys held. A caller keeping the records as rows also writes
    /// each entry's [`InboundChanges::replay_entry`]. `store` must be the
    /// value the batch was made from, unchanged ([`Error::Stale`]
    /// otherwise).
    pub fn prekey_store_pickle_without_replay(
        &self,
        store: &PrekeyStore<K>,
    ) -> Result<PrekeyStorePickle, Error> {
        self.state.store_pickle(store, false)
    }
    /// The prekey store as it must be stored, replay records inline. Its
    /// cost grows with the replay records. As above otherwise.
    pub fn prekey_store_pickle(&self, store: &PrekeyStore<K>) -> Result<PrekeyStorePickle, Error> {
        self.state.store_pickle(store, true)
    }
    /// The account and prekey store as one pickle, without the replay
    /// records. Checked as both [`PreparedBatch::account_pickle`] and
    /// [`PreparedBatch::prekey_store_pickle`] are.
    pub fn device_pickle_without_replay(
        &self,
        account: &Account,
        store: &PrekeyStore<K>,
    ) -> Result<DevicePickle, Error> {
        self.state.device_pickle(account, store, false)
    }
    /// The account and prekey store as one pickle, replay records inline.
    pub fn device_pickle(
        &self,
        account: &Account,
        store: &PrekeyStore<K>,
    ) -> Result<DevicePickle, Error> {
        self.state.device_pickle(account, store, true)
    }

    /// After the caller's transaction committed: puts the written state
    /// into memory in place (memory then equals what was written, with no
    /// unwritten change) and returns each exchange's session, record and
    /// plaintext, for the application.
    ///
    /// `account` and `store` must be the state this was made from
    /// ([`PreparedBatch::is_current`]); otherwise [`Error::Stale`], and the
    /// batch comes back unchanged: reload the stored state and use
    /// [`PreparedBatch::recover`]. A reloaded store is never the value the
    /// batch was made from, so committing on a reload is refused. This check
    /// sees memory only: it cannot know whether the write landed, so a
    /// caller that commits on the same, unreloaded memory after a failed or
    /// unknown write releases plaintext for a write that may not exist
    /// (README, "What `commit` can and cannot know").
    #[allow(clippy::result_large_err)]
    pub fn commit(
        self,
        account: &mut Account,
        store: &mut PrekeyStore<K>,
    ) -> Result<Vec<Inbound>, (Error, Self)> {
        let Self { state, entries } = self;
        match state.commit(account, store) {
            Ok(()) => Ok(entries.into_iter().map(BatchEntry::into_inbound).collect()),
            Err(state) => Err((Error::Stale, Self { state, entries })),
        }
    }

    /// After a reload of the stored state, when the caller does not know
    /// whether this write landed (the transaction's outcome was unknown, or
    /// [`PreparedBatch::commit`] was [`Error::Stale`]): matches on the
    /// write's random id, which the stored state keeps among its last
    /// [`WRITE_HISTORY`] writes, whatever else changed since.
    ///
    /// `Ok`: the write landed; its exchanges come back for the application
    /// (their derived state was stored with them) and nothing is changed.
    /// `Err`: the id is not there; the exchanges come back pending. Either
    /// the write did not land, or more than [`WRITE_HISTORY`] writes
    /// landed after it. Prepare them again: success means it did not land.
    /// [`Error::Replay`], [`Error::UnknownKemPrekey`] or
    /// [`Error::UnknownOneTimeKey`] means the message was accepted by some
    /// write (which stored its derived state with it), *or its keys are
    /// gone*: if this write did not land and, before the reload, another
    /// write removed the one-time key or the ML-KEM prekey the message
    /// names (`remove_one_time_prekey`, two rotations, a fallback key
    /// forgotten), the message is refused and what it carried was never
    /// stored. Under the section 9 lock, where the reload follows the
    /// uncertain write at once, no such write comes between; the refusal
    /// alone does not prove which happened (README, "If the write
    /// fails").
    #[allow(clippy::result_large_err)]
    pub fn recover(self, store: &PrekeyStore<K>) -> Result<Vec<Inbound>, Vec<PendingInbound<K>>> {
        if self.state.landed(store) {
            Ok(self
                .entries
                .into_iter()
                .map(BatchEntry::into_inbound)
                .collect())
        } else {
            Err(self.into_pending())
        }
    }

    /// Back to the pending exchanges, to fold into another write.
    pub fn into_pending(self) -> Vec<PendingInbound<K>> {
        self.entries.into_iter().map(|e| e.pending).collect()
    }
}

/// A write of one accepted exchange: [`PreparedBatch`] with exactly one
/// entry, from [`PendingInbound::prepare`]. The same protocol, written for
/// one first message.
pub struct PreparedInbound<K: Kem = DefaultKem> {
    state: WriteState<K>,
    entry: BatchEntry<K>,
}

impl<K: Kem> fmt::Debug for PreparedInbound<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedInbound")
            .field("session_id", &self.entry.pending.session.session_id())
            .field("record", &self.entry.pending.record)
            .field("base_generation", &self.state.base_generation)
            .field("generation", &self.state.delta.generation)
            .field("changes", &self.entry.changes)
            .finish_non_exhaustive()
    }
}

impl<K: Kem> PreparedInbound<K> {
    /// The record to store with the session.
    pub fn record(&self) -> &SessionRecord {
        self.entry.record()
    }
    /// What the exchange changes.
    pub fn changes(&self) -> &InboundChanges {
        self.entry.changes()
    }
    /// The new session's id.
    pub fn session_id(&self) -> String {
        self.entry.session_id()
    }
    /// The new session's pickle, to store with its record.
    pub fn session_pickle(&self) -> SessionPickle {
        self.entry.session_pickle()
    }
    /// See [`BatchEntry::plaintext_for_durable_write`]: for the write's own
    /// transaction only, never the application before the commit.
    pub fn plaintext_for_durable_write(&self) -> Zeroizing<Vec<u8>> {
        self.entry.plaintext_for_durable_write()
    }
    /// See [`PreparedBatch::base_generation`].
    pub fn base_generation(&self) -> u64 {
        self.state.base_generation
    }
    /// See [`PreparedBatch::generation`].
    pub fn generation(&self) -> u64 {
        self.state.delta.generation
    }
    /// The write's random id: as [`PreparedBatch::write_id`].
    pub fn write_id(&self) -> WriteId {
        WriteId(self.state.delta.write_id)
    }
    /// See [`PreparedBatch::is_current`].
    pub fn is_current(&self, account: &Account, store: &PrekeyStore<K>) -> bool {
        self.state.is_current(account, store)
    }
    /// See [`PreparedBatch::account_pickle`].
    pub fn account_pickle(&self, account: &Account) -> Result<AccountPickle, Error> {
        self.state.account_pickle(account)
    }
    /// See [`PreparedBatch::prekey_store_pickle_without_replay`].
    pub fn prekey_store_pickle_without_replay(
        &self,
        store: &PrekeyStore<K>,
    ) -> Result<PrekeyStorePickle, Error> {
        self.state.store_pickle(store, false)
    }
    /// See [`PreparedBatch::prekey_store_pickle`].
    pub fn prekey_store_pickle(&self, store: &PrekeyStore<K>) -> Result<PrekeyStorePickle, Error> {
        self.state.store_pickle(store, true)
    }
    /// See [`PreparedBatch::device_pickle_without_replay`].
    pub fn device_pickle_without_replay(
        &self,
        account: &Account,
        store: &PrekeyStore<K>,
    ) -> Result<DevicePickle, Error> {
        self.state.device_pickle(account, store, false)
    }
    /// See [`PreparedBatch::device_pickle`].
    pub fn device_pickle(
        &self,
        account: &Account,
        store: &PrekeyStore<K>,
    ) -> Result<DevicePickle, Error> {
        self.state.device_pickle(account, store, true)
    }
    /// See [`PreparedBatch::commit`].
    #[allow(clippy::result_large_err)]
    pub fn commit(
        self,
        account: &mut Account,
        store: &mut PrekeyStore<K>,
    ) -> Result<Inbound, (Error, Self)> {
        let Self { state, entry } = self;
        match state.commit(account, store) {
            Ok(()) => Ok(entry.into_inbound()),
            Err(state) => Err((Error::Stale, Self { state, entry })),
        }
    }
    /// See [`PreparedBatch::recover`].
    #[allow(clippy::result_large_err)]
    pub fn recover(self, store: &PrekeyStore<K>) -> Result<Inbound, PendingInbound<K>> {
        if self.state.landed(store) {
            Ok(self.entry.into_inbound())
        } else {
            Err(self.entry.pending)
        }
    }
    /// Back to the pending exchange, to prepare against another state.
    pub fn into_pending(self) -> PendingInbound<K> {
        self.entry.pending
    }
}

/// The responder (section 9, steps 2 to 10). Step 1, finding the sender's
/// device object in the device store, is the caller's; `initiator` is that
/// object, verified.
///
/// This only reads `account` and `store`. It returns a [`PendingInbound`]:
/// the session, its record and the plaintext, held back, and what step 11
/// must change. [`PendingInbound::prepare`] then builds the state to
/// persist and [`PreparedInbound::commit`] releases the plaintext. Section 9
/// requires steps 4 to 11 to run under a lock that excludes every other user
/// of the same stored state, and step 11 to be committed as one durable
/// transaction before the plaintext is released.
#[allow(clippy::too_many_arguments)]
pub fn create_inbound<K: Kem>(
    account: &Account,
    local_user: &str,
    local_device: &str,
    store: &PrekeyStore<K>,
    initiator: &VerifiedDevice,
    pre_key: &PreKeyMessage,
    kem_key_id: &str,
    kem_ciphertext: &[u8],
) -> Result<PendingInbound<K>, Error> {
    if store.identity_key() != account.curve25519_key() {
        return Err(Error::Inconsistent("identity key"));
    }
    let core = inbound_core(
        account,
        *account.ed25519_key().as_bytes(),
        local_user,
        local_device,
        store,
        initiator.party(),
        pre_key,
        kem_key_id,
        kem_ciphertext,
    )?;
    let record = SessionRecord::new(
        Role::Responder,
        kem_key_id,
        core.kem_last_resort,
        core.one_time_fallback,
        initiator,
    );
    Ok(PendingInbound {
        identity: account.curve25519_key(),
        one_time_key: core.one_time_key,
        one_time_fallback: core.one_time_fallback,
        kem_key_id: kem_key_id.to_owned(),
        kem_made: core.kem_made,
        last_resort: core.kem_last_resort,
        tag: core.tag,
        session: core.session,
        record,
        plaintext: core.plaintext,
        kem: PhantomData,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(a: &Account, user: &str, id: &str) -> VerifiedDevice {
        let o = json!({ "user_id": user, "device_id": id, "algorithms": [ALGORITHM],
            "keys": { format!("curve25519:{id}"): a.curve25519_key().to_base64(), format!("ed25519:{id}"): a.ed25519_key().to_base64() } });
        VerifiedDevice::from_signed_json(
            &sign_object(a, user, id, o).unwrap().to_string(),
            user,
            id,
        )
        .unwrap()
    }

    #[test]
    fn a_full_replay_record_accepts_no_further_exchange() {
        let (mut acct, alice) = (Account::new(), Account::new());
        let mut store: PrekeyStore = PrekeyStore::new(&acct);
        let id = store.rotate_reusable_keys(&mut acct, 0).unwrap().kem_key_id;
        let entries = &mut store
            .secrets
            .get_mut(&id)
            .unwrap()
            .reusable
            .as_mut()
            .unwrap()
            .seen;
        for i in 0..MAX_REPLAY_RECORD as u32 {
            let mut t = [0u8; 32];
            t[..4].copy_from_slice(&i.to_be_bytes());
            entries.insert(t);
        }
        assert_eq!(store.replay_record_len(&id), MAX_REPLAY_RECORD);
        assert_eq!(
            store.rotation_due(0),
            Some(RotationReason::ReplayRecordFull)
        );
        // A real exchange under that prekey: the check sits at 9.5 and refuses it.
        let (adev, bdev) = (device(&alice, "@a:x", "A"), device(&acct, "@b:y", "B"));
        let key = acct.generate_one_time_keys(1).created[0];
        acct.mark_keys_as_published();
        let otk = CurveOneTimeKey::from_signed_json(
            &sign_object(&acct, "@b:y", "B", json!({ "key": key.to_base64() }))
                .unwrap()
                .to_string(),
            &bdev,
        )
        .unwrap();
        let signed = store.signed_prekey(&acct, "@b:y", "B", &id).unwrap()
            [format!("{KEM_KEY_ALGORITHM}:{id}")]
        .to_string();
        let kem = KemPrekey::from_signed_json(&signed, &id, &bdev).unwrap();
        let mut o = create_outbound(&alice, "@a:x", "A", &bdev, &otk, &kem).unwrap();
        let OlmMessage::PreKey(m) = o.session.encrypt("x").unwrap() else {
            unreachable!()
        };
        let err = create_inbound(
            &acct,
            "@b:y",
            "B",
            &store,
            &adev,
            &m,
            &id,
            &o.kem_ciphertext,
        )
        .unwrap_err();
        assert_eq!(err, Error::ReplayRecordFull);
        assert_eq!(acct.stored_one_time_key_count(), 1, "nothing spent");
    }

    #[test]
    fn at_most_two_last_resort_prekeys_and_the_oldest_goes_with_its_record() {
        let mut acct = Account::new();
        let mut store: PrekeyStore = PrekeyStore::new(&acct);
        let first = store.rotate_reusable_keys(&mut acct, 0).unwrap();
        store
            .secrets
            .get_mut(&first.kem_key_id)
            .unwrap()
            .reusable
            .as_mut()
            .unwrap()
            .seen
            .insert([1; 32]);
        let second = store.rotate_reusable_keys(&mut acct, 10).unwrap();
        let (one_time, _) = store.generate_one_time_prekey(11).unwrap();
        let third = store.rotate_reusable_keys(&mut acct, 20).unwrap();
        assert_eq!(
            store.last_resort_ids(),
            vec![second.kem_key_id.clone(), third.kem_key_id.clone()]
        );
        assert!(!store.secrets.contains_key(&first.kem_key_id));
        assert_eq!(
            store.replay_record_len(&first.kem_key_id),
            0,
            "the record lives and dies with the seed"
        );
        assert!(
            store.secrets.contains_key(&one_time),
            "one-time prekeys are not counted"
        );
        // The account moved in step: the first fallback key is gone with its prekey.
        assert_eq!(
            fallback_keys(&acct).unwrap(),
            FallbackKeys {
                current: Some(third.fallback_key),
                previous: Some(second.fallback_key)
            }
        );
        assert!(acct.find_one_time_key(&first.fallback_key).is_none());
        store.check_consistency(&acct).unwrap();
    }

    #[test]
    fn fallback_keys_are_read_from_the_account_itself() {
        let mut acct = Account::new();
        assert_eq!(fallback_keys(&acct).unwrap(), FallbackKeys::default());
        acct.generate_one_time_keys(3);
        let otk = acct.generate_one_time_keys(1).created[0];
        acct.generate_fallback_key();
        let k1 = *acct.fallback_key().values().next().unwrap();
        acct.mark_keys_as_published();
        let before = serde_json::to_string(&acct.pickle()).unwrap();
        assert_eq!(
            fallback_keys(&acct).unwrap(),
            FallbackKeys {
                current: Some(k1),
                previous: None
            }
        );
        assert_eq!(
            serde_json::to_string(&acct.pickle()).unwrap(),
            before,
            "reading changes nothing"
        );
        acct.generate_fallback_key();
        let k2 = *acct.fallback_key().values().next().unwrap();
        acct.mark_keys_as_published();
        assert_eq!(
            fallback_keys(&acct).unwrap(),
            FallbackKeys {
                current: Some(k2),
                previous: Some(k1)
            }
        );
        assert!(is_fallback_key(&acct, &k1).unwrap() && is_fallback_key(&acct, &k2).unwrap());
        assert!(
            !is_fallback_key(&acct, &otk).unwrap(),
            "a one-time key is not one"
        );
        acct.forget_fallback_key();
        assert_eq!(
            fallback_keys(&acct).unwrap(),
            FallbackKeys {
                current: Some(k2),
                previous: None
            }
        );
    }

    #[test]
    fn fallback_keys_agree_with_what_vodozemacs_api_reveals_on_a_copy() {
        // The earlier way of reading them, kept as a cross-check: on a copy,
        // generate_fallback_key returns the public half of the key it pushes
        // out of the previous slot, so generating twice names the previous
        // key and then the current one.
        let via_api = |a: &Account| {
            let mut copy = copy_account(a);
            let previous = copy.generate_fallback_key();
            let current = copy.generate_fallback_key();
            FallbackKeys { current, previous }
        };
        let mut acct = Account::new();
        for step in 0..4 {
            assert_eq!(fallback_keys(&acct).unwrap(), via_api(&acct), "step {step}");
            acct.generate_fallback_key();
            if step % 2 == 0 {
                acct.mark_keys_as_published();
            }
        }
        acct.forget_fallback_key();
        assert_eq!(fallback_keys(&acct).unwrap(), via_api(&acct));
    }

    #[test]
    fn debug_output_carries_no_secret() {
        let mut acct = Account::new();
        let mut store: PrekeyStore = PrekeyStore::new(&acct);
        store.generate_one_time_prekey(0).unwrap();
        store.rotate_reusable_keys(&mut acct, 0).unwrap();
        let seeds: Vec<String> = store
            .secrets
            .values()
            .map(|s| s.seed.iter().map(|b| format!("{b:02x}")).collect())
            .collect();
        let pickle = store.pickle();
        let device = pickle_device(&acct, &store);
        for shown in [
            format!("{store:?}"),
            format!("{pickle:?}"),
            format!("{device:?}"),
        ] {
            for seed in &seeds {
                assert!(!shown.contains(&seed[..16]), "{shown}");
            }
            assert!(!shown.to_lowercase().contains("seed"), "{shown}");
        }
        assert!(format!("{store:?}").contains("kem_prekeys: 2"));
        assert!(format!("{pickle:?}").contains("prekeys: 2"));
    }

    #[test]
    fn a_seed_lives_at_one_heap_address_while_the_map_grows() {
        let mut store: PrekeyStore = PrekeyStore::new(&Account::new());
        let (id, _) = store.generate_one_time_prekey(0).unwrap();
        let at = |s: &PrekeyStore| std::ptr::from_ref::<[u8; 64]>(&s.secrets[&id].seed) as usize;
        let before = at(&store);
        for i in 0..200 {
            store.generate_one_time_prekey(i).unwrap();
        }
        assert_eq!(
            at(&store),
            before,
            "rehashing moved the box, not the seed: no unerased copy is left"
        );
    }
}
