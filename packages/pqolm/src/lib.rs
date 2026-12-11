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
mod schedule;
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

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use vodozemac::{
    olm::{Account, OlmMessage, PreKeyMessage, Session, SessionConfig, SessionKeys},
    Curve25519PublicKey, Curve25519SecretKey, Ed25519PublicKey, Ed25519Signature,
};
use zeroize::Zeroizing;

use kem::{DefaultKem, Kem, CIPHERTEXT_LEN, PUBLIC_LEN, SEED_LEN};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Party A: claimed the keys and sent the first message.
    Initiator,
    /// Party B: published the keys and accepted the first message.
    Responder,
}

/// The record stored with every session of this protocol (section 13). A
/// stored session without one is not a session of this protocol and is never
/// used. Public values only.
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

/// The responder's result. The caller stores the session, its record and the
/// changed account and prekey store in one transaction, and only then
/// releases `plaintext` (section 9).
pub struct Inbound {
    /// The Olm session.
    pub session: Session,
    /// The record to store with it.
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
    if one_time_key.device != *device || kem.device != *device {
        return Err(Error::ObjectsFromDifferentDevices);
    }
    // 6.9
    let base = Curve25519SecretKey::new();
    let base_public = Curve25519PublicKey::from(&base);
    let identity = account.curve25519_secret_key();
    let dh1 = identity
        .diffie_hellman(&one_time_key.key)
        .ok_or(Error::NonContributory)?;
    let dh2 = base
        .diffie_hellman(&device.curve25519)
        .ok_or(Error::NonContributory)?;
    let dh3 = base
        .diffie_hellman(&one_time_key.key)
        .ok_or(Error::NonContributory)?;
    // 6.10
    let m = random::<32>()?;
    let (ct, ss) = K::encapsulate(kem.public.as_slice(), &m).ok_or(Error::InvalidKemKey)?;
    drop(m);
    // 6.11
    let (ik_a, ed_a) = (account.curve25519_key(), account.ed25519_key());
    let ctx = Transcript {
        initiator: Party {
            user_id: local_user,
            device_id: local_device,
            curve25519: ik_a.as_bytes(),
            ed25519: ed_a.as_bytes(),
        },
        responder: device.party(),
        base_key: base_public.as_bytes(),
        one_time_key: one_time_key.key.as_bytes(),
        one_time_fallback: one_time_key.fallback,
        kem_key_id: &kem.key_id,
        kem_last_resort: kem.last_resort,
        kem_public: kem.public.as_slice(),
        kem_ciphertext: ct.as_slice(),
    }
    .context()?;
    let keys = schedule(dh1.as_bytes(), dh2.as_bytes(), dh3.as_bytes(), &ss, &ctx);
    drop((dh1, dh2, dh3, ss));
    // 6.12
    let ratchet = random::<32>()?;
    let session_keys = SessionKeys {
        identity_key: ik_a,
        base_key: base_public,
        one_time_key: one_time_key.key,
    };
    let session = Session::from_root_key_material(
        session_config(),
        session_keys,
        &keys.root,
        &keys.chain,
        &ratchet,
    );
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

// ---- the responder's keys --------------------------------------------------------

struct KemSecret {
    seed: Zeroizing<[u8; SEED_LEN]>,
    last_resort: bool,
    made: u64,
}

/// The responder's ML-KEM prekey secrets (64-byte seeds, never an expanded
/// key), the replay records of its last-resort prekeys, and its own record
/// of which Curve25519 keys are fallback keys.
///
/// Generate and forget Curve25519 fallback keys through this store
/// ([`PrekeyStore::generate_fallback_key`], [`PrekeyStore::forget_fallback_key`]),
/// not on the account directly: the responder's `FB` comes from this record,
/// and a key it does not know as a fallback key is taken as a one-time key, so
/// the derivation then disagrees and the exchange is refused.
pub struct PrekeyStore<K: Kem = DefaultKem> {
    secrets: HashMap<String, KemSecret>,
    seen: HashMap<String, HashSet<[u8; 32]>>,
    fallback: [Option<Curve25519PublicKey>; 2],
    made: u64,
    kem: PhantomData<K>,
}

impl<K: Kem> Default for PrekeyStore<K> {
    fn default() -> Self {
        Self {
            secrets: HashMap::new(),
            seen: HashMap::new(),
            fallback: [None, None],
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
    /// Makes an ML-KEM prekey from a fresh seed; returns `(key id, public key)`.
    /// A device holds at most [`MAX_REUSABLE_KEYS`] last-resort prekeys:
    /// making another erases the oldest, with its replay record.
    pub fn generate(&mut self, last_resort: bool) -> Result<(String, Vec<u8>), Error> {
        let seed = random::<SEED_LEN>()?;
        let key_id = loop {
            // 16 random bytes: unique among the device's prekeys for its life
            // without a counter that must survive a restore.
            let id = vodozemac::base64_encode(*random::<16>()?);
            if !self.secrets.contains_key(&id) {
                break id;
            }
        };
        let public = K::public_from_seed(&seed).to_vec();
        if last_resort {
            let held = self.last_resort_ids();
            if held.len() >= MAX_REUSABLE_KEYS {
                self.remove(&held[0]);
            }
        }
        self.made += 1;
        self.secrets.insert(
            key_id.clone(),
            KemSecret {
                seed,
                last_resort,
                made: self.made,
            },
        );
        Ok((key_id, public))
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
        let public = K::public_from_seed(&secret.seed);
        let mut object = json!({
            "algorithm": KEM_KEY_ALGORITHM, "user_id": user_id, "device_id": device_id,
            "key_id": key_id, "key": vodozemac::base64_encode(public.as_slice()),
        });
        if secret.last_resort {
            object["fallback"] = json!(true);
        }
        Ok(
            json!({ format!("{KEM_KEY_ALGORITHM}:{key_id}"): sign_object(account, user_id, device_id, object)? }),
        )
    }

    /// Ids of the last-resort prekeys held, oldest first.
    pub fn last_resort_ids(&self) -> Vec<String> {
        let mut held: Vec<(&String, u64)> = self
            .secrets
            .iter()
            .filter(|(_, s)| s.last_resort)
            .map(|(id, s)| (id, s.made))
            .collect();
        held.sort_by_key(|(_, made)| *made);
        held.into_iter().map(|(id, _)| id.clone()).collect()
    }

    /// Erases a prekey's seed and its replay record (retirement, section 11).
    pub fn remove(&mut self, key_id: &str) {
        self.secrets.remove(key_id);
        self.seen.remove(key_id);
    }

    /// Retires every last-resort prekey and the previous fallback key at once
    /// (section 11, after a restore). The caller then makes and publishes new
    /// reusable keys of both kinds.
    pub fn retire_reusable_keys(&mut self, account: &mut Account) {
        for id in self.last_resort_ids() {
            self.remove(&id);
        }
        self.forget_fallback_key(account);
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
        self.seen.get(key_id).map_or(0, HashSet::len)
    }

    /// Makes a new Curve25519 fallback key on the account and records it as
    /// one. The previous one stays usable until forgotten; the one before is
    /// gone, as in vodozemac. Returns the new public key.
    pub fn generate_fallback_key(&mut self, account: &mut Account) -> Option<Curve25519PublicKey> {
        account.generate_fallback_key();
        let new = account.fallback_key().into_values().next()?;
        self.fallback = [Some(new), self.fallback[0]];
        Some(new)
    }

    /// Forgets the previous Curve25519 fallback key, on the account and here.
    pub fn forget_fallback_key(&mut self, account: &mut Account) {
        account.forget_fallback_key();
        self.fallback[1] = None;
    }

    /// The Curve25519 fallback keys this store has recorded, current first.
    pub fn fallback_keys(&self) -> Vec<Curve25519PublicKey> {
        self.fallback.iter().flatten().copied().collect()
    }

    /// The responder's own record: is `key` one of its fallback keys?
    pub fn is_fallback_key(&self, key: &Curve25519PublicKey) -> bool {
        self.fallback.iter().flatten().any(|k| k == key)
    }
}

fn replay_tag(base_key: &Curve25519PublicKey, ciphertext: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(base_key.as_bytes())
        .chain_update(ciphertext)
        .finalize()
        .into()
}

/// The responder (section 9, steps 2 to 11). Step 1, finding the sender's
/// device object in the device store, is the caller's; `initiator` is that
/// object, verified. Nothing changes unless the first message decrypts.
///
/// Section 9 requires steps 4 to 11 to run under a lock that excludes every
/// other user of the same store, and the changes of step 11 to be committed
/// as one durable transaction before the plaintext is released. The caller
/// provides both: this function changes `account` and `store` in memory
/// only, and only after the tag verified.
#[allow(clippy::too_many_arguments)]
pub fn create_inbound<K: Kem>(
    account: &mut Account,
    local_user: &str,
    local_device: &str,
    store: &mut PrekeyStore<K>,
    initiator: &VerifiedDevice,
    pre_key: &PreKeyMessage,
    kem_key_id: &str,
    kem_ciphertext: &[u8],
) -> Result<Inbound, Error> {
    // 9.2
    if pre_key.identity_key() != initiator.curve25519 {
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
    let last_resort = secret.last_resort;
    // 9.5
    let tag = replay_tag(&pre_key.base_key(), ct);
    if let Some(seen) = store.seen.get(kem_key_id) {
        if seen.contains(&tag) {
            return Err(Error::Replay);
        }
        if seen.len() >= MAX_REPLAY_RECORD {
            return Err(Error::ReplayRecordFull);
        }
    }
    // 9.6: FB from the responder's own record, never from the message.
    let one_time_public = pre_key.one_time_key();
    let one_time_fallback = store.is_fallback_key(&one_time_public);
    let one_time = account
        .find_one_time_key(&one_time_public)
        .ok_or(Error::UnknownOneTimeKey)?;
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
    let (ik_b, ed_b) = (account.curve25519_key(), account.ed25519_key());
    let ctx = Transcript {
        initiator: initiator.party(),
        responder: Party {
            user_id: local_user,
            device_id: local_device,
            curve25519: ik_b.as_bytes(),
            ed25519: ed_b.as_bytes(),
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
    // 9.11: accepted. Only now is anything spent or recorded.
    if !one_time_fallback {
        account.remove_one_time_key(one_time_public);
    }
    if last_resort {
        store
            .seen
            .entry(kem_key_id.to_owned())
            .or_default()
            .insert(tag);
    } else {
        store.remove(kem_key_id);
    }
    let record = SessionRecord::new(
        Role::Responder,
        kem_key_id,
        last_resort,
        one_time_fallback,
        initiator,
    );
    Ok(Inbound {
        session,
        record,
        plaintext,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_replay_record_accepts_no_further_exchange() {
        let mut store: PrekeyStore = PrekeyStore::default();
        let (id, _) = store.generate(true).unwrap();
        let entries = store.seen.entry(id.clone()).or_default();
        for i in 0..MAX_REPLAY_RECORD as u32 {
            let mut t = [0u8; 32];
            t[..4].copy_from_slice(&i.to_be_bytes());
            entries.insert(t);
        }
        assert_eq!(store.replay_record_len(&id), MAX_REPLAY_RECORD);
        // A real exchange under that prekey: the check sits at 9.5 and refuses it.
        let (mut acct, alice) = (Account::new(), Account::new());
        let device = |a: &Account, user: &str, id: &str| {
            let o = json!({ "user_id": user, "device_id": id, "algorithms": [ALGORITHM],
                "keys": { format!("curve25519:{id}"): a.curve25519_key().to_base64(), format!("ed25519:{id}"): a.ed25519_key().to_base64() } });
            VerifiedDevice::from_signed_json(
                &sign_object(a, user, id, o).unwrap().to_string(),
                user,
                id,
            )
            .unwrap()
        };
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
            &mut acct,
            "@b:y",
            "B",
            &mut store,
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
        let mut store: PrekeyStore = PrekeyStore::default();
        let (first, _) = store.generate(true).unwrap();
        store.seen.entry(first.clone()).or_default().insert([1; 32]);
        let (second, _) = store.generate(true).unwrap();
        let (one_time, _) = store.generate(false).unwrap();
        let (third, _) = store.generate(true).unwrap();
        assert_eq!(store.last_resort_ids(), vec![second, third]);
        assert!(!store.secrets.contains_key(&first));
        assert_eq!(
            store.replay_record_len(&first),
            0,
            "the record lives and dies with the seed"
        );
        assert!(
            store.secrets.contains_key(&one_time),
            "one-time prekeys are not counted"
        );
    }

    #[test]
    fn the_store_tracks_current_and_previous_fallback_keys_like_the_account() {
        let (mut acct, mut store) = (Account::new(), PrekeyStore::<DefaultKem>::default());
        let k1 = store.generate_fallback_key(&mut acct).unwrap();
        acct.mark_keys_as_published();
        let k2 = store.generate_fallback_key(&mut acct).unwrap();
        acct.mark_keys_as_published();
        assert!(store.is_fallback_key(&k1) && store.is_fallback_key(&k2));
        assert!(acct.find_one_time_key(&k1).is_some());
        let k3 = store.generate_fallback_key(&mut acct).unwrap();
        assert!(
            !store.is_fallback_key(&k1) && acct.find_one_time_key(&k1).is_none(),
            "the account and the record both drop the oldest"
        );
        store.forget_fallback_key(&mut acct);
        assert!(!store.is_fallback_key(&k2) && acct.find_one_time_key(&k2).is_none());
        assert!(store.is_fallback_key(&k3));
    }

    #[test]
    fn debug_output_carries_no_secret() {
        let mut store: PrekeyStore = PrekeyStore::default();
        store.generate(false).unwrap();
        let seed_hex: String = store
            .secrets
            .values()
            .next()
            .unwrap()
            .seed
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let shown = format!("{store:?}");
        assert!(shown.contains("kem_prekeys: 1"), "{shown}");
        assert!(!shown.contains(&seed_hex[..16]));
        assert!(!shown.to_lowercase().contains("seed"));
    }
}
