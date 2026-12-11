//! The to-device event content of section 8, and the first checks of
//! section 9 on it.
//!
//! ```json
//! {
//!   "algorithm": "x.olm-mlkem768.v3",
//!   "sender_key": "<IK_A, base64>",
//!   "ciphertext": { "<IK_B, base64>": { "type": 0, "body": "<pre-key message, base64>" } },
//!   "x.kem": { "key_id": "<kid>", "ciphertext": "<CT, base64>" }
//! }
//! ```
//!
//! Which stored session may open a message (section 9) is the caller's:
//! this module only reads the content and refuses what section 8 and 9 say
//! is never processed.

use std::collections::BTreeMap;

use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use vodozemac::{
    olm::{OlmMessage, PreKeyMessage, Session},
    Curve25519PublicKey,
};

use crate::{Error, SessionRecord, ALGORITHM, KEM_CIPHERTEXT_LEN, KEM_CONTENT_FIELD};

/// The `x.kem` member: the prekey id and the ciphertext. As serde, an object
/// of exactly these two members (any other member is refused), the
/// ciphertext as unpadded base64; its length is checked where the content is
/// read ([`ToDeviceContent`], [`parse_content`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KemFields {
    /// `kid`.
    pub key_id: String,
    /// `CT`.
    #[serde(with = "base64_bytes")]
    pub ciphertext: Vec<u8>,
}

mod base64_bytes {
    use super::*;

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&vodozemac::base64_encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        vodozemac::base64_decode(String::deserialize(d)?).map_err(de::Error::custom)
    }
}

/// Section 8's content as a serde type, without its `algorithm` member (the
/// caller's event type carries the name): what a client library deserializes
/// an `m.room.encrypted` to-device content under [`ALGORITHM`] into.
///
/// Reading it refuses, as [`parse_content`] does: a `ciphertext` map that
/// does not hold exactly one message, or whose key is not a Curve25519 key;
/// `x.kem` on a normal message; `x.kem` that is present but `null`, not an
/// object, missing or mistyping a member, carrying any other member, or
/// holding a ciphertext that is not base64 or not [`KEM_CIPHERTEXT_LEN`]
/// bytes. A pre-key message without `x.kem` is read as one: which session may
/// open it is decided when it is decrypted ([`Incoming::require_kem`]).
/// Other members of the content are ignored, as Matrix clients ignore them;
/// `org.matrix.msgid` is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Wire", into = "Wire")]
pub struct ToDeviceContent {
    /// `sender_key`: the initiator's identity key.
    pub sender_key: Curve25519PublicKey,
    /// The one key of the `ciphertext` map: the recipient's identity key.
    pub recipient_key: Curve25519PublicKey,
    /// The Olm message under it.
    pub message: OlmMessage,
    /// `org.matrix.msgid`, if present.
    pub message_id: Option<String>,
    /// `x.kem`: with pre-key messages only.
    pub kem: Option<KemFields>,
}

#[derive(Serialize, Deserialize)]
struct Wire {
    #[serde(with = "crate::pickle::curve_b64")]
    sender_key: Curve25519PublicKey,
    ciphertext: BTreeMap<String, OlmMessage>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "org.matrix.msgid"
    )]
    message_id: Option<String>,
    // Present means an object of exactly the right shape (`null` is refused).
    #[serde(
        rename = "x.kem",
        default,
        deserialize_with = "kem_present",
        skip_serializing_if = "Option::is_none"
    )]
    kem: Option<KemFields>,
}

fn kem_present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<KemFields>, D::Error> {
    KemFields::deserialize(d).map(Some)
}

impl TryFrom<Wire> for ToDeviceContent {
    type Error = Error;

    fn try_from(wire: Wire) -> Result<Self, Error> {
        let mut messages = wire.ciphertext.into_iter();
        let (Some((recipient, message)), None) = (messages.next(), messages.next()) else {
            return Err(Error::Malformed("ciphertext: not exactly one message"));
        };
        let recipient_key = Curve25519PublicKey::from_base64(&recipient)
            .map_err(|_| Error::Malformed("ciphertext: recipient key"))?;
        match (&message, &wire.kem) {
            (OlmMessage::Normal(_), Some(_)) => Err(Error::Malformed("x.kem on a normal message")),
            (_, Some(kem)) if kem.ciphertext.len() != KEM_CIPHERTEXT_LEN => {
                Err(Error::BadKemCiphertextLength)
            }
            _ => Ok(Self {
                sender_key: wire.sender_key,
                recipient_key,
                message,
                message_id: wire.message_id,
                kem: wire.kem,
            }),
        }
    }
}

impl From<ToDeviceContent> for Wire {
    fn from(c: ToDeviceContent) -> Self {
        Self {
            sender_key: c.sender_key,
            ciphertext: BTreeMap::from([(c.recipient_key.to_base64(), c.message)]),
            message_id: c.message_id,
            kem: c.kem,
        }
    }
}

/// What the content carried for this device.
#[derive(Debug, Clone)]
pub enum Incoming {
    /// A pre-key message (`type` 0) and its `x.kem`, if present. A pre-key
    /// message that no stored session opens needs it: see [`Incoming::require_kem`].
    PreKey {
        /// `sender_key`.
        sender_key: Curve25519PublicKey,
        /// The Olm pre-key message.
        message: PreKeyMessage,
        /// `x.kem`.
        kem: Option<KemFields>,
    },
    /// A normal message (`type` 1), for an existing session only.
    Normal {
        /// `sender_key`.
        sender_key: Curve25519PublicKey,
        /// The Olm message.
        message: OlmMessage,
    },
}

impl Incoming {
    /// The `x.kem` of a pre-key message that no stored session opened: if it
    /// is missing, the message is refused (section 9).
    pub fn require_kem(&self) -> Result<(&PreKeyMessage, &KemFields), Error> {
        match self {
            Incoming::PreKey {
                message,
                kem: Some(kem),
                ..
            } => Ok((message, kem)),
            Incoming::PreKey { kem: None, .. } => Err(Error::MissingKem),
            Incoming::Normal { .. } => Err(Error::Malformed("not a pre-key message")),
        }
    }
}

/// Reads an `m.room.encrypted` to-device content addressed to the device
/// whose identity key is `own_identity_key`. Refuses content whose
/// `algorithm` is not [`ALGORITHM`] (it is not processed at all), everything
/// [`ToDeviceContent`] refuses, with the same checks, and content addressed
/// to another device.
pub fn parse_content(
    content: &str,
    own_identity_key: &Curve25519PublicKey,
) -> Result<Incoming, Error> {
    let v: Value = serde_json::from_str(content).map_err(|_| Error::Malformed("content"))?;
    if v.get("algorithm").and_then(Value::as_str) != Some(ALGORITHM) {
        return Err(Error::WrongAlgorithm);
    }
    let wire: Wire = serde_json::from_value(v).map_err(|_| Error::Malformed("content"))?;
    let c = ToDeviceContent::try_from(wire)?;
    if c.recipient_key != *own_identity_key {
        return Err(Error::Malformed("no ciphertext for this device"));
    }
    Ok(match c.message {
        OlmMessage::PreKey(message) => Incoming::PreKey {
            sender_key: c.sender_key,
            message,
            kem: c.kem,
        },
        message @ OlmMessage::Normal(_) => Incoming::Normal {
            sender_key: c.sender_key,
            message,
        },
    })
}

/// Builds the content for one Olm message to one device. `kem` (the prekey id
/// and `CT`) must be given with every pre-key message of the session and with
/// no normal message.
pub fn content(
    sender_key: &Curve25519PublicKey,
    recipient_key: &Curve25519PublicKey,
    message: &OlmMessage,
    kem: Option<(&str, &[u8])>,
) -> Result<Value, Error> {
    let (message_type, body) = message.clone().to_parts();
    match (message_type, kem) {
        (0, Some((key_id, ct))) if ct.len() == KEM_CIPHERTEXT_LEN => Ok(json!({
            "algorithm": ALGORITHM,
            "sender_key": sender_key.to_base64(),
            "ciphertext": { recipient_key.to_base64(): { "type": 0, "body": vodozemac::base64_encode(body) } },
            KEM_CONTENT_FIELD: { "key_id": key_id, "ciphertext": vodozemac::base64_encode(ct) },
        })),
        (1, None) => Ok(json!({
            "algorithm": ALGORITHM,
            "sender_key": sender_key.to_base64(),
            "ciphertext": { recipient_key.to_base64(): { "type": 1, "body": vodozemac::base64_encode(body) } },
        })),
        (0, _) => Err(Error::MissingKem),
        _ => Err(Error::Malformed("x.kem on a normal message")),
    }
}

/// Encrypts `plaintext` on a session of this protocol and builds its content
/// for the peer the record names: `x.kem` (the record's prekey id and `CT`) on
/// every pre-key message, none on a normal one (section 8).
///
/// Once the session has decrypted a reply, the record forgets `CT` first
/// ([`SessionRecord::forget_kem_ciphertext_if_answered`]); store the record
/// again with the session afterwards. If the session would send a pre-key
/// message and the record holds no `CT` (a responder's record never sends
/// one), it is refused with [`Error::MissingKem`] before the ratchet moves.
pub fn encrypt(
    session: &mut Session,
    record: &mut SessionRecord,
    sender_key: Curve25519PublicKey,
    plaintext: &[u8],
    message_id: Option<String>,
) -> Result<ToDeviceContent, Error> {
    record.forget_kem_ciphertext_if_answered(session);
    let kem = match (session.has_received_message(), &record.kem_ciphertext) {
        (true, _) => None,
        (false, Some(ct)) if ct.len() == KEM_CIPHERTEXT_LEN => Some(KemFields {
            key_id: record.kem_key_id.clone(),
            ciphertext: ct.clone(),
        }),
        (false, _) => return Err(Error::MissingKem),
    };
    let message = session
        .encrypt(plaintext)
        .map_err(|_| Error::Malformed("plaintext"))?;
    // The ratchet decides the message type; it matches what was read above.
    let kem = match &message {
        OlmMessage::PreKey(_) => kem,
        OlmMessage::Normal(_) => None,
    };
    Ok(ToDeviceContent {
        sender_key,
        recipient_key: record.peer_curve25519,
        message,
        message_id,
        kem,
    })
}
