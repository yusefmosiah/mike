//! The WebAssembly surface (wasm-bindgen): a thin shell over the handshake.
//! It builds and signs the objects a device uploads, runs both sides, and
//! reads and writes the event content. There is no classical Olm entry point
//! here: no export creates or accepts an `m.olm.v1.curve25519-aes-sha2`
//! session (`wasm-tests/surface.test.mjs` checks the export list).
//!
//! The responder is two-phase, as in the Rust API: `create_inbound` returns
//! a pending exchange and changes nothing; `commit_inbound` prepares it
//! against the device as it is now and applies it, and only then is the
//! first plaintext readable. Freeing the pending value instead spends
//! nothing. This surface keeps the device in memory and has no persistence:
//! the prepare, write and commit protocol of the Rust API (README, "The
//! responder's state") is the client integration's, on the Rust types.

use serde_json::{json, Value};
use vodozemac::{
    olm::{Account, OlmMessage, Session},
    Curve25519PublicKey,
};
use wasm_bindgen::prelude::*;
use zeroize::Zeroizing;

use crate::{
    create_inbound, create_outbound, event, sign_object, CurveOneTimeKey, Error, KemPrekey,
    PendingInbound, PrekeyStore, ReusableKeys, SessionRecord, VerifiedDevice, ALGORITHM,
    KEM_KEY_ALGORITHM, LABEL, ROOM_ALGORITHM, SIGNED_CURVE25519,
};

fn je(e: impl ToString) -> JsError {
    JsError::new(&e.to_string())
}

/// The session algorithm.
#[wasm_bindgen]
pub fn algorithm() -> String {
    ALGORITHM.to_owned()
}
/// The ML-KEM prekey algorithm.
#[wasm_bindgen]
pub fn kem_key_algorithm() -> String {
    KEM_KEY_ALGORITHM.to_owned()
}
/// The room algorithm.
#[wasm_bindgen]
pub fn room_algorithm() -> String {
    ROOM_ALGORITHM.to_owned()
}
/// The derivation label.
#[wasm_bindgen]
pub fn derivation_label() -> String {
    LABEL.to_owned()
}

/// A device: its Olm account and its prekey store.
#[wasm_bindgen]
pub struct PqAccount {
    inner: Account,
    user_id: String,
    device_id: String,
    store: PrekeyStore,
}

/// A session of this protocol, with its record.
#[wasm_bindgen]
pub struct PqSession {
    inner: Session,
    record: SessionRecord,
    kem_ciphertext: Vec<u8>,
    own_key: Curve25519PublicKey,
    first_plaintext: Option<Zeroizing<Vec<u8>>>,
}

/// An accepted first message, not yet committed: nothing is spent and the
/// plaintext is not readable until `PqAccount.commit_inbound` takes it.
#[wasm_bindgen]
pub struct PqPendingInbound {
    inner: Option<PendingInbound>,
}

impl PqAccount {
    fn signed(&self, object: Value) -> Result<Value, JsError> {
        sign_object(&self.inner, &self.user_id, &self.device_id, object).map_err(je)
    }
    /// The new reusable pair's signed objects, as one map, marked published.
    fn publish_reusable(&mut self, keys: &ReusableKeys) -> Result<String, JsError> {
        let mut out = serde_json::Map::new();
        for (id, key) in self.inner.fallback_key() {
            if key == keys.fallback_key {
                out.insert(
                    format!("{SIGNED_CURVE25519}:{}", id.to_base64()),
                    self.signed(json!({ "key": key.to_base64(), "fallback": true }))?,
                );
            }
        }
        if out.is_empty() {
            return Err(je("no fallback key"));
        }
        let kem = self
            .store
            .signed_prekey(
                &self.inner,
                &self.user_id,
                &self.device_id,
                &keys.kem_key_id,
            )
            .map_err(je)?;
        if let Value::Object(kem) = kem {
            out.extend(kem);
        }
        self.inner.mark_keys_as_published();
        self.store.mark_published().map_err(je)?;
        Ok(Value::Object(out).to_string())
    }
}

#[wasm_bindgen]
impl PqAccount {
    /// A new device with fresh keys.
    #[wasm_bindgen(constructor)]
    pub fn new(user_id: &str, device_id: &str) -> PqAccount {
        let inner = Account::new();
        let store = PrekeyStore::new(&inner);
        PqAccount {
            inner,
            user_id: user_id.to_owned(),
            device_id: device_id.to_owned(),
            store,
        }
    }
    /// `IK`, base64.
    pub fn curve25519_key(&self) -> String {
        self.inner.curve25519_key().to_base64()
    }
    /// `SK`, base64.
    pub fn ed25519_key(&self) -> String {
        self.inner.ed25519_key().to_base64()
    }
    /// The signed device object. Its `algorithms` lists this protocol's
    /// session and room algorithms and nothing classical.
    pub fn device_keys(&self) -> Result<String, JsError> {
        Ok(self
            .signed(json!({
                "user_id": self.user_id, "device_id": self.device_id, "algorithms": [ALGORITHM, ROOM_ALGORITHM],
                "keys": { format!("curve25519:{}", self.device_id): self.curve25519_key(), format!("ed25519:{}", self.device_id): self.ed25519_key() },
            }))?
            .to_string())
    }
    /// One signed Curve25519 one-time key, as `{"signed_curve25519:<id>": {...}}`.
    pub fn generate_one_time_key(&mut self) -> Result<String, JsError> {
        let created = self.inner.generate_one_time_keys(1).created;
        let mut out = serde_json::Map::new();
        for (id, key) in self.inner.one_time_keys() {
            if created.contains(&key) {
                out.insert(
                    format!("{SIGNED_CURVE25519}:{}", id.to_base64()),
                    self.signed(json!({ "key": key.to_base64() }))?,
                );
            }
        }
        self.inner.mark_keys_as_published();
        Ok(Value::Object(out).to_string())
    }
    /// Replaces the reusable pair (section 11) at `now` (seconds since the
    /// Unix epoch): a new last-resort ML-KEM prekey and a new Curve25519
    /// fallback key, made together. Returns both signed objects as one map,
    /// `{"x.mlkem768:<id>": {...}, "signed_curve25519:<id>": {...}}`.
    pub fn rotate_reusable_keys(&mut self, now: u64) -> Result<String, JsError> {
        let keys = self
            .store
            .rotate_reusable_keys(&mut self.inner, now)
            .map_err(je)?;
        self.publish_reusable(&keys)
    }
    /// Section 11 after a restore: erases both reusable pairs at once, with
    /// no grace, and returns a new pair as `rotate_reusable_keys` does.
    pub fn retire_after_restore(&mut self, now: u64) -> Result<String, JsError> {
        let keys = self
            .store
            .retire_after_restore(&mut self.inner, now)
            .map_err(je)?;
        self.publish_reusable(&keys)
    }
    /// One signed one-time ML-KEM-768 prekey, made at `now`, as
    /// `{"x.mlkem768:<id>": {...}}`.
    pub fn generate_kem_prekey(&mut self, now: u64) -> Result<String, JsError> {
        let (key_id, _) = self.store.generate_one_time_prekey(now).map_err(je)?;
        let signed = self
            .store
            .signed_prekey(&self.inner, &self.user_id, &self.device_id, &key_id)
            .map_err(je)?
            .to_string();
        self.store.mark_published().map_err(je)?;
        Ok(signed)
    }
    /// Number of ML-KEM prekeys held.
    pub fn kem_prekeys_held(&self) -> usize {
        self.store.len()
    }
    /// Erases one one-time ML-KEM prekey's seed. Returns whether it was held
    /// (last-resort prekeys go only with their fallback key, by rotation).
    pub fn retire_kem_prekey(&mut self, key_id: &str) -> Result<bool, JsError> {
        self.store.remove_one_time_prekey(key_id).map_err(je)
    }
    /// The initiator: the target's device object, the claimed Curve25519
    /// object, and the claimed prekey object with the id it came under, all
    /// whole. There is no way to start from bare keys.
    pub fn create_outbound(
        &self,
        their_user: &str,
        their_device: &str,
        device_keys: &str,
        one_time_key: &str,
        kem_key_id: &str,
        kem_prekey: &str,
    ) -> Result<PqSession, JsError> {
        let device =
            VerifiedDevice::from_signed_json(device_keys, their_user, their_device).map_err(je)?;
        let otk = CurveOneTimeKey::from_signed_json(one_time_key, &device).map_err(je)?;
        let kem = KemPrekey::from_signed_json(kem_prekey, kem_key_id, &device).map_err(je)?;
        let o = create_outbound(
            &self.inner,
            &self.user_id,
            &self.device_id,
            &device,
            &otk,
            &kem,
        )
        .map_err(je)?;
        Ok(PqSession {
            inner: o.session,
            record: o.record,
            kem_ciphertext: o.kem_ciphertext,
            own_key: self.inner.curve25519_key(),
            first_plaintext: None,
        })
    }
    /// The responder: the sender's device object from the device store, and
    /// the event's content as received. The only way in. Changes nothing:
    /// the result is committed by `commit_inbound`.
    pub fn create_inbound(
        &self,
        their_user: &str,
        their_device: &str,
        device_keys: &str,
        content: &str,
    ) -> Result<PqPendingInbound, JsError> {
        let device =
            VerifiedDevice::from_signed_json(device_keys, their_user, their_device).map_err(je)?;
        let incoming = event::parse_content(content, &self.inner.curve25519_key()).map_err(je)?;
        let (message, kem) = incoming.require_kem().map_err(je)?;
        if let event::Incoming::PreKey { sender_key, .. } = &incoming {
            if *sender_key != device.curve25519() {
                return Err(je(Error::IdentityMismatch));
            }
        }
        let inner = create_inbound(
            &self.inner,
            &self.user_id,
            &self.device_id,
            &self.store,
            &device,
            message,
            &kem.key_id,
            &kem.ciphertext,
        )
        .map_err(je)?;
        Ok(PqPendingInbound { inner: Some(inner) })
    }
    /// Commits a pending exchange made by `create_inbound` on this device:
    /// it is checked against the device as it is now (another exchange may
    /// have committed since), the one-time key and seed are spent (or the
    /// replay entry recorded), and the session's first plaintext becomes
    /// readable. A refusal changes nothing and leaves the pending value as
    /// it was (`Replay`, `UnknownKemPrekey` or `UnknownOneTimeKey` for an
    /// exchange this device has already accepted). A pending value is
    /// committed at most once.
    pub fn commit_inbound(&mut self, pending: &mut PqPendingInbound) -> Result<PqSession, JsError> {
        let p = pending
            .inner
            .take()
            .ok_or_else(|| je("already committed"))?;
        let prepared = match p.prepare(&self.inner, &self.store) {
            Ok(prepared) => prepared,
            Err((e, p)) => {
                pending.inner = Some(p);
                return Err(je(e));
            }
        };
        let inbound = match prepared.commit(&mut self.inner, &mut self.store) {
            Ok(inbound) => inbound,
            Err((e, prepared)) => {
                pending.inner = Some(prepared.into_pending());
                return Err(je(e));
            }
        };
        // Committed: nothing after this may fail. The plaintext is kept as
        // bytes and read by `first_plaintext`.
        Ok(PqSession {
            inner: inbound.session,
            record: inbound.record,
            kem_ciphertext: Vec::new(),
            own_key: self.inner.curve25519_key(),
            first_plaintext: Some(inbound.plaintext),
        })
    }
    /// Signs any object with this device's key (known-answer builds only:
    /// the tests use it to make objects that must be refused).
    #[cfg(feature = "kat")]
    pub fn kat_sign_object(&self, object: &str) -> Result<String, JsError> {
        Ok(self
            .signed(serde_json::from_str(object).map_err(je)?)?
            .to_string())
    }
}

#[wasm_bindgen]
impl PqPendingInbound {
    /// The session id the exchange will have (empty once committed).
    pub fn session_id(&self) -> String {
        self.inner
            .as_ref()
            .map(PendingInbound::session_id)
            .unwrap_or_default()
    }
    /// The session's record (section 13), as JSON (empty once committed).
    pub fn record(&self) -> String {
        self.inner
            .as_ref()
            .map(|p| p.record().to_json().to_string())
            .unwrap_or_default()
    }
}

#[wasm_bindgen]
impl PqSession {
    /// The Olm session id.
    pub fn session_id(&self) -> String {
        self.inner.session_id()
    }
    /// The session's record (section 13), as JSON.
    pub fn record(&self) -> String {
        self.record.to_json().to_string()
    }
    /// Whether the exchange used a last-resort ML-KEM prekey (`LR`).
    pub fn used_last_resort(&self) -> bool {
        self.record.kem_last_resort
    }
    /// Whether the exchange used a Curve25519 fallback key (`FB`).
    pub fn used_fallback_key(&self) -> bool {
        self.record.one_time_fallback
    }
    /// The decrypted first message, on the responder's side. An error if it
    /// is not UTF-8; the session stands either way.
    pub fn first_plaintext(&self) -> Result<Option<String>, JsError> {
        self.first_plaintext
            .as_ref()
            .map(|bytes| std::str::from_utf8(bytes).map(str::to_owned).map_err(je))
            .transpose()
    }
    /// Encrypts and returns the to-device content for the peer, with `x.kem`
    /// on every pre-key message.
    pub fn encrypt(&mut self, plaintext: &str) -> Result<String, JsError> {
        let message = self.inner.encrypt(plaintext).map_err(je)?;
        let kem = match &message {
            OlmMessage::PreKey(_) => Some((
                self.record.kem_key_id.as_str(),
                self.kem_ciphertext.as_slice(),
            )),
            OlmMessage::Normal(_) => None,
        };
        Ok(
            event::content(&self.own_key, &self.record.peer_curve25519, &message, kem)
                .map_err(je)?
                .to_string(),
        )
    }
    /// Decrypts a later to-device content from the peer on this session.
    pub fn decrypt(&mut self, content: &str) -> Result<String, JsError> {
        let (from, message) = match event::parse_content(content, &self.own_key).map_err(je)? {
            event::Incoming::PreKey {
                sender_key: from,
                message,
                ..
            } => (from, OlmMessage::PreKey(message)),
            event::Incoming::Normal {
                sender_key: from,
                message,
            } => (from, message),
        };
        // Only the peer this session was made with.
        if from != self.record.peer_curve25519 {
            return Err(je(Error::IdentityMismatch));
        }
        String::from_utf8(self.inner.decrypt(&message).map_err(je)?).map_err(je)
    }
}

// Known-answer entry points, so the standard's vectors and the handshake
// vectors run inside the WebAssembly build. Hex in, hex out; an empty string
// means "refused". Built only with the `kat` feature.

#[cfg(feature = "kat")]
mod kat_exports {
    use wasm_bindgen::prelude::*;

    use crate::kat;
    use crate::kem::DefaultKem;

    fn unhex(s: &str) -> Option<Vec<u8>> {
        if !s.len().is_multiple_of(2) {
            return None;
        }
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
            .collect()
    }
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// `"<ek hex>:<expanded dk hex>"` for a seed.
    #[wasm_bindgen]
    pub fn kat_kem_keygen(seed_hex: &str) -> String {
        let Some(Ok(seed)) = unhex(seed_hex).map(<[u8; 64]>::try_from) else {
            return String::new();
        };
        let (ek, dk) = kat::kem_keygen_expanded(&seed);
        if ek != kat::kem_public::<DefaultKem>(&seed) {
            return String::new();
        }
        format!("{}:{}", hex(&ek), hex(&dk))
    }
    /// `"<ct hex>:<k hex>"`, or empty if the key is refused.
    #[wasm_bindgen]
    pub fn kat_kem_encaps(ek_hex: &str, m_hex: &str) -> String {
        let (Some(ek), Some(Ok(m))) = (unhex(ek_hex), unhex(m_hex).map(<[u8; 32]>::try_from))
        else {
            return String::new();
        };
        kat::kem_encaps::<DefaultKem>(&ek, &m)
            .map(|(c, k)| format!("{}:{}", hex(&c), hex(&k)))
            .unwrap_or_default()
    }
    /// `k` hex from a seed and a ciphertext.
    #[wasm_bindgen]
    pub fn kat_kem_decaps_seed(seed_hex: &str, c_hex: &str) -> String {
        let (Some(Ok(seed)), Some(c)) = (unhex(seed_hex).map(<[u8; 64]>::try_from), unhex(c_hex))
        else {
            return String::new();
        };
        kat::kem_decaps_seed::<DefaultKem>(&seed, &c)
            .map(|k| hex(&k))
            .unwrap_or_default()
    }
    /// `k` hex from an expanded key and a ciphertext.
    #[wasm_bindgen]
    pub fn kat_kem_decaps_expanded(dk_hex: &str, c_hex: &str) -> String {
        let (Some(dk), Some(c)) = (unhex(dk_hex), unhex(c_hex)) else {
            return String::new();
        };
        kat::kem_decaps_expanded(&dk, &c)
            .map(|k| hex(&k))
            .unwrap_or_default()
    }
    /// A positive handshake vector's input in, the vector with `out` back.
    #[wasm_bindgen]
    pub fn kat_handshake(input_json: &str) -> String {
        crate::vectors::run(input_json).unwrap_or_default()
    }
    /// A negative handshake vector in, its outcome code back.
    #[wasm_bindgen]
    pub fn kat_negative(vector_json: &str) -> String {
        crate::vectors::run_negative(vector_json).unwrap_or_default()
    }
}
