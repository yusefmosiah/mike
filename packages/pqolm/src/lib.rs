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
mod pickle;
mod schedule;
mod store;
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
    fallback_keys, is_fallback_key, pickle_device, pickle_device_without_replay, supply_shortfall,
    unpickle_device, unpickle_device_with_replay, DevicePickle, FallbackKeys, PrekeyStore,
    PrekeyStorePickle, ReplayEntry, ReusableKeys, RotationReason, DEVICE_PICKLE_VERSION,
    MAX_COUNTER, MAX_TIME, PREKEY_STORE_PICKLE_VERSION, REUSABLE_GRACE_SECS, REUSABLE_MAX_AGE_SECS,
    ROTATE_AFTER_USE_SECS, SUPPLY_LOW_WATER, SUPPLY_TARGET,
};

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
    /// [`PreparedInbound`]: the account or the prekey store is not the state
    /// the exchange was prepared from (another exchange committed, keys were
    /// generated). Nothing was changed, and the prepared value is returned.
    Stale,
    /// A time past [`MAX_TIME`] was given. Nothing was changed.
    TimeOutOfRange,
    /// A store counter would pass [`MAX_COUNTER`]. Nothing was changed.
    Exhausted,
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
/// is a JSON object of exactly these members, keys as base64. The
/// `algorithm` member is its version: a record naming any other algorithm is
/// refused when read, as is any unknown member.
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
}

impl SessionRecord {
    fn new(role: Role, kem_key_id: &str, lr: bool, fb: bool, peer: &VerifiedDevice) -> Self {
        Self {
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
    /// The record as JSON, for storage beside the session's pickle.
    pub fn to_json(&self) -> Value {
        json!({
            "algorithm": self.algorithm,
            "role": match self.role { Role::Initiator => "initiator", Role::Responder => "responder" },
            "kem_key_id": self.kem_key_id,
            "kem_last_resort": self.kem_last_resort,
            "one_time_fallback": self.one_time_fallback,
            "peer_user_id": self.peer_user_id,
            "peer_device_id": self.peer_device_id,
            "peer_curve25519": self.peer_curve25519.to_base64(),
            "peer_ed25519": self.peer_ed25519.to_base64(),
        })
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
        Ok(Self {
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
    /// The record to store with it.
    pub record: SessionRecord,
    /// `CT`, sent in [`KEM_CONTENT_FIELD`].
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
    let record = SessionRecord::new(
        Role::Initiator,
        &kem.key_id,
        kem.last_resort,
        one_time_key.fallback,
        device,
    );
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

    /// Step 11 against the caller's current state: checks that this exchange
    /// can still be accepted from `account` and `store` as they are now, and
    /// returns the state to persist.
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
        match self.check_and_build(account, store) {
            Ok(built) => Ok(built.with(self)),
            Err(e) => Err((e, self)),
        }
    }

    fn check_and_build(&self, account: &Account, store: &PrekeyStore<K>) -> Result<Built, Error> {
        if account.curve25519_key() != self.identity || store.identity_key() != self.identity {
            return Err(Error::Inconsistent("identity key"));
        }
        let secret = store
            .secrets
            .get(&self.kem_key_id)
            .filter(|s| s.made == self.kem_made && s.reusable.is_some() == self.last_resort)
            .ok_or(Error::UnknownKemPrekey)?;
        if let Some(r) = &secret.reusable {
            if r.seen.contains(&self.tag) {
                return Err(Error::Replay);
            }
            if r.seen.len() >= MAX_REPLAY_RECORD {
                return Err(Error::ReplayRecordFull);
            }
        }
        account
            .find_one_time_key(&self.one_time_key)
            .ok_or(Error::UnknownOneTimeKey)?;
        // The account after step 11, built from the account as it is now.
        let mut next_account = copy_account(account);
        if next_account
            .remove_one_time_key(self.one_time_key)
            .is_none()
            != self.one_time_fallback
        {
            // A key does not change kind; refuse rather than guess.
            return Err(Error::UnknownOneTimeKey);
        }
        let current_fallback = fallback_keys(account)?.current;
        let reusable_keys_used = (self.one_time_fallback
            && current_fallback == Some(self.one_time_key))
            || (self.last_resort
                && store.current_last_resort_id() == Some(self.kem_key_id.as_str()));
        let account_digest = account_digest(account).ok_or(Error::Malformed("account pickle"))?;
        let delta = StoreDelta {
            kem_key_id: self.kem_key_id.clone(),
            last_resort: self.last_resort,
            tag: self.tag,
            mark_used: reusable_keys_used,
            generation: store.next_generation()?,
            write_id: *random::<16>()?,
        };
        let store_pickle = store.pickle_with(Some(&delta), false);
        let changes = InboundChanges {
            removed_one_time_key: (!self.one_time_fallback).then_some(self.one_time_key),
            erased_kem_prekey: (!self.last_resort).then(|| self.kem_key_id.clone()),
            replay_entry: self.last_resort.then(|| ReplayEntry {
                kem_key_id: self.kem_key_id.clone(),
                tag: self.tag,
            }),
            reusable_keys_used,
        };
        Ok(Built {
            base_generation: store.generation(),
            account_digest,
            next_account,
            store_pickle,
            delta,
            changes,
        })
    }
}

/// What [`PendingInbound::prepare`] builds.
struct Built {
    base_generation: u64,
    account_digest: [u8; 32],
    next_account: Account,
    store_pickle: PrekeyStorePickle,
    delta: StoreDelta,
    changes: InboundChanges,
}

impl Built {
    fn with<K: Kem>(self, pending: PendingInbound<K>) -> PreparedInbound<K> {
        PreparedInbound {
            pending,
            base_generation: self.base_generation,
            account_digest: self.account_digest,
            next_account: self.next_account,
            store_pickle: self.store_pickle,
            delta: self.delta,
            changes: self.changes,
        }
    }
}

/// An accepted exchange checked against the state it was prepared from, with
/// that state after step 11 ready to persist. The only value that gives out
/// state to write.
///
/// The caller, holding its lock (section 9) from [`create_inbound`] to the
/// commit:
///
/// 1. calls [`PreparedInbound::is_current`] immediately before writing, and
///    if it is false does not write (`into_pending`, then prepare again);
/// 2. writes the account pickle, the store pickle, the session pickle and the
///    record in one transaction that succeeds only if the stored generation
///    is still [`PreparedInbound::base_generation`], and stores
///    [`PreparedInbound::generation`];
/// 3. after that transaction committed, calls [`PreparedInbound::commit`].
///
/// If the transaction failed because the stored generation moved, the
/// caller reloads the stored state and prepares again (or reruns
/// [`create_inbound`] for the same message). Dropping this value instead
/// spends nothing. README, "The responder's state", has the whole protocol.
pub struct PreparedInbound<K: Kem = DefaultKem> {
    pending: PendingInbound<K>,
    base_generation: u64,
    account_digest: [u8; 32],
    next_account: Account,
    store_pickle: PrekeyStorePickle,
    delta: StoreDelta,
    changes: InboundChanges,
}

impl<K: Kem> fmt::Debug for PreparedInbound<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedInbound")
            .field("session_id", &self.pending.session.session_id())
            .field("record", &self.pending.record)
            .field("base_generation", &self.base_generation)
            .field("generation", &self.delta.generation)
            .field("changes", &self.changes)
            .finish_non_exhaustive()
    }
}

impl<K: Kem> PreparedInbound<K> {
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
    /// The store generation this was prepared from: the stored generation
    /// the caller's write must find (compare-and-swap).
    pub fn base_generation(&self) -> u64 {
        self.base_generation
    }
    /// The store generation after this exchange: what the write stores.
    pub fn generation(&self) -> u64 {
        self.delta.generation
    }
    /// The account as it must be stored: the one-time key removed if `FB`
    /// was 0.
    pub fn account_pickle(&self) -> AccountPickle {
        self.next_account.pickle()
    }
    /// The prekey store as it must be stored, without its replay records
    /// ([`PrekeyStore::pickle_without_replay`]): the seed erased if `LR` was
    /// 0, the entry counted if 1. A caller storing the replay records
    /// separately also writes [`InboundChanges::replay_entry`].
    pub fn prekey_store_pickle_without_replay(&self) -> PrekeyStorePickle {
        self.store_pickle.duplicate()
    }
    /// The account and prekey store as one pickle, without the replay
    /// records.
    pub fn device_pickle_without_replay(&self) -> DevicePickle {
        DevicePickle::new(self.account_pickle(), self.store_pickle.duplicate())
    }
    /// The prekey store as it must be stored, replay records inline, built
    /// from `store`, which must be the state this was prepared from (else
    /// [`Error::Stale`]). Its cost grows with the replay records.
    pub fn prekey_store_pickle(&self, store: &PrekeyStore<K>) -> Result<PrekeyStorePickle, Error> {
        if store.generation() != self.base_generation {
            return Err(Error::Stale);
        }
        Ok(store.pickle_with(Some(&self.delta), true))
    }
    /// The account and prekey store as one pickle, replay records inline
    /// (see [`PreparedInbound::prekey_store_pickle`]).
    pub fn device_pickle(&self, store: &PrekeyStore<K>) -> Result<DevicePickle, Error> {
        Ok(DevicePickle::new(
            self.account_pickle(),
            self.prekey_store_pickle(store)?,
        ))
    }

    /// Whether `account` and `store` are still exactly the state this was
    /// prepared from: the store's generation is the base generation and the
    /// account is unchanged. The caller MUST check this immediately before
    /// writing and must not write if it is false. Its cost is the account's
    /// serialization, never the replay records.
    ///
    /// This sees only this process's memory. It does not protect the stored
    /// state from another process or another copy: that is the caller's
    /// lock and its compare-and-swap on the stored generation.
    pub fn is_current(&self, account: &Account, store: &PrekeyStore<K>) -> bool {
        store.generation() == self.base_generation
            && store.identity_key() == self.pending.identity
            && account_digest(account) == Some(self.account_digest)
    }

    /// After the caller's transaction committed: puts the written state into
    /// memory and returns the session, its record and the plaintext.
    ///
    /// Two states are accepted. Either `account` and `store` are the state
    /// this was prepared from ([`PreparedInbound::is_current`]), and step 11
    /// is applied to them in place; or they were reloaded from storage after
    /// this exchange's own write (the store is at
    /// [`PreparedInbound::generation`] and its last write is this one), and
    /// nothing is changed. Anything else is [`Error::Stale`], and the
    /// prepared value comes back with it, plaintext unread, so nothing is
    /// lost: if the write did land, reload and commit again; if it did not,
    /// [`PreparedInbound::into_pending`] and prepare again.
    #[allow(clippy::result_large_err)]
    pub fn commit(
        self,
        account: &mut Account,
        store: &mut PrekeyStore<K>,
    ) -> Result<Inbound, (Error, Self)> {
        if self.is_current(account, store) {
            *account = self.next_account;
            store.apply(&self.delta);
        } else if !(store.generation() == self.delta.generation
            && store.last_accept() == Some(self.delta.write_id)
            && store.identity_key() == self.pending.identity
            && account.curve25519_key() == self.pending.identity)
        {
            return Err((Error::Stale, self));
        }
        let p = self.pending;
        Ok(Inbound {
            session: p.session,
            record: p.record,
            plaintext: p.plaintext,
        })
    }

    /// Back to the pending exchange, to prepare against another state.
    pub fn into_pending(self) -> PendingInbound<K> {
        self.pending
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
