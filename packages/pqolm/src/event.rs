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

use serde_json::{json, Value};
use vodozemac::{
    olm::{OlmMessage, PreKeyMessage},
    Curve25519PublicKey,
};

use crate::{Error, ALGORITHM, KEM_CIPHERTEXT_LEN, KEM_CONTENT_FIELD};

/// The `x.kem` member: the prekey id and the ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KemFields {
    /// `kid`.
    pub key_id: String,
    /// `CT`.
    pub ciphertext: Vec<u8>,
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
/// `algorithm` is not [`ALGORITHM`] (it is not processed at all), and a
/// normal message that carries `x.kem` (section 8 says it is absent).
pub fn parse_content(
    content: &str,
    own_identity_key: &Curve25519PublicKey,
) -> Result<Incoming, Error> {
    let v: Value = serde_json::from_str(content).map_err(|_| Error::Malformed("content"))?;
    if v.get("algorithm").and_then(Value::as_str) != Some(ALGORITHM) {
        return Err(Error::WrongAlgorithm);
    }
    let sender_key = v
        .get("sender_key")
        .and_then(Value::as_str)
        .and_then(|s| Curve25519PublicKey::from_base64(s).ok())
        .ok_or(Error::Malformed("sender_key"))?;
    let mine = v
        .get("ciphertext")
        .and_then(|c| c.get(own_identity_key.to_base64()))
        .ok_or(Error::Malformed("no ciphertext for this device"))?;
    let message_type = mine
        .get("type")
        .and_then(Value::as_u64)
        .ok_or(Error::Malformed("type"))?;
    let body = mine
        .get("body")
        .and_then(Value::as_str)
        .ok_or(Error::Malformed("body"))?;
    let kem = match v.get(KEM_CONTENT_FIELD) {
        None => None,
        Some(k) => {
            let key_id = k
                .get("key_id")
                .and_then(Value::as_str)
                .ok_or(Error::Malformed("x.kem key_id"))?
                .to_owned();
            let ciphertext = k
                .get("ciphertext")
                .and_then(Value::as_str)
                .and_then(|s| vodozemac::base64_decode(s).ok())
                .ok_or(Error::Malformed("x.kem ciphertext"))?;
            Some(KemFields { key_id, ciphertext })
        }
    };
    match message_type {
        0 => {
            let message = PreKeyMessage::from_base64(body)
                .map_err(|_| Error::Malformed("pre-key message"))?;
            Ok(Incoming::PreKey {
                sender_key,
                message,
                kem,
            })
        }
        1 => {
            if kem.is_some() {
                return Err(Error::Malformed("x.kem on a normal message"));
            }
            let message = OlmMessage::from_parts(
                1,
                &vodozemac::base64_decode(body).map_err(|_| Error::Malformed("body"))?,
            )
            .map_err(|_| Error::Malformed("message"))?;
            Ok(Incoming::Normal {
                sender_key,
                message,
            })
        }
        _ => Err(Error::Malformed("type")),
    }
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
