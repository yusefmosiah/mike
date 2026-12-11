//! Handshake vectors (section 14), built only with the `kat` feature.
//!
//! A positive vector gives every secret input and every derived value,
//! computed on the initiator's side and again on the responder's, which must
//! agree. A negative vector gives the same inputs plus one change to what
//! one side sees, and the outcome the change must have: a refusal with a
//! named reason, or keys that differ (so the first message's tag fails at
//! 9.10). The format is language-neutral; `gocross/` reads the same files.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use vodozemac::olm::{Account, OlmMessage, PreKeyMessage, Session};
use vodozemac::{Curve25519PublicKey, Curve25519SecretKey};
use zeroize::Zeroizing;

use crate::kat;
use crate::kem::{DefaultKem, Kem, CIPHERTEXT_LEN, PUBLIC_LEN};
use crate::schedule::{schedule, Party, Transcript};
use crate::{
    create_inbound, create_outbound_using, inbound_core, outbound_core, sign_object, Claimed,
    CurveOneTimeKey, Error, KemPrekey, Local, PrekeyStore, Randomness, VerifiedDevice, ALGORITHM,
    KEM_KEY_ALGORITHM,
};

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex_vec(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn unhex<const N: usize>(v: &Value, name: &str) -> Option<[u8; N]> {
    unhex_vec(v.get(name)?.as_str()?)?.try_into().ok()
}

/// The fields every vector's input carries.
pub const INPUT_FIELDS: &[&str] = &[
    "initiator_user_id",
    "initiator_device_id",
    "responder_user_id",
    "responder_device_id",
    "initiator_identity_secret",
    "initiator_ed25519_public",
    "responder_identity_secret",
    "responder_ed25519_public",
    "base_secret",
    "one_time_secret",
    "one_time_fallback",
    "kem_seed",
    "kem_m",
    "kem_key_id",
    "kem_last_resort",
];

/// Deterministic inputs for vector number `n` (SHA-256 of a counter). The two
/// flags run through all four combinations as `n` counts.
pub fn inputs(n: u32) -> Value {
    let r = |tag: &str| -> [u8; 32] {
        Sha256::digest(format!("pqolm vector {n} {tag}").as_bytes()).into()
    };
    let seed = [r("kem d"), r("kem z")].concat();
    json!({
        "initiator_user_id": format!("@alice{n}:a.example"), "initiator_device_id": format!("ADEVICE{n}"),
        "responder_user_id": format!("@bob{n}:b.example"), "responder_device_id": format!("BDEVICE{n}"),
        "initiator_identity_secret": hex(&r("ika")), "initiator_ed25519_public": hex(&r("eda")),
        "responder_identity_secret": hex(&r("ikb")), "responder_ed25519_public": hex(&r("edb")),
        "base_secret": hex(&r("base")), "one_time_secret": hex(&r("otk")), "one_time_fallback": (n / 2) % 2 == 1,
        "kem_seed": hex(&seed), "kem_m": hex(&r("kem m")),
        "kem_key_id": format!("AAAAAAAAAA{n}"), "kem_last_resort": n % 2 == 1,
    })
}

/// The two input members the wrapper vectors add to [`INPUT_FIELDS`]: the
/// Ed25519 secret seeds behind `initiator_ed25519_public` and
/// `responder_ed25519_public`.
pub const WRAPPER_INPUT_FIELDS: &[&str] = &["initiator_ed25519_seed", "responder_ed25519_seed"];

/// Inputs for wrapper vector number `n`: as [`inputs`], from a counter of
/// their own, except that each Ed25519 public key is the real public key of
/// a seed (SHA-256 of the counter), and the seeds are included, so that the
/// exchange can run through the public, signed-object entry points
/// ([`through_wrappers`]). Every other implementation reads the file as an
/// ordinary positive vector file; the seeds are extra members it ignores.
pub fn wrapper_inputs(n: u32) -> Value {
    let r = |tag: &str| -> [u8; 32] {
        Sha256::digest(format!("pqolm wrapper vector {n} {tag}").as_bytes()).into()
    };
    let seed = [r("kem d"), r("kem z")].concat();
    let (eda, edb) = (r("ed25519 a"), r("ed25519 b"));
    let public = |s: &[u8; 32]| {
        *vodozemac::Ed25519SecretKey::from_slice(s)
            .public_key()
            .as_bytes()
    };
    json!({
        "initiator_user_id": format!("@alice{n}:a.example"), "initiator_device_id": format!("AWRAPPER{n}"),
        "responder_user_id": format!("@bob{n}:b.example"), "responder_device_id": format!("BWRAPPER{n}"),
        "initiator_identity_secret": hex(&r("ika")), "initiator_ed25519_public": hex(&public(&eda)),
        "responder_identity_secret": hex(&r("ikb")), "responder_ed25519_public": hex(&public(&edb)),
        "initiator_ed25519_seed": hex(&eda), "responder_ed25519_seed": hex(&edb),
        "base_secret": hex(&r("base")), "one_time_secret": hex(&r("otk")), "one_time_fallback": (n / 2) % 2 == 1,
        "kem_seed": hex(&seed), "kem_m": hex(&r("kem m")),
        "kem_key_id": format!("WRAPPER{n}"), "kem_last_resort": n % 2 == 1,
    })
}

/// What one exchange produced, or why it stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Both sides derived; `out` holds every derived value.
    Agree(Value),
    /// Both sides derived different keys: the first message's tag fails.
    KeysDiffer,
    /// A side refused before deriving, with a reason code.
    Refused(&'static str),
}

impl Outcome {
    /// The code a negative vector's `expect` names.
    pub fn code(&self) -> String {
        match self {
            Outcome::Agree(_) => "keys_agree".into(),
            Outcome::KeysDiffer => "keys_differ".into(),
            Outcome::Refused(r) => format!("refused:{r}"),
        }
    }
}

/// One side's view of the public values: what it binds.
struct View {
    initiator_user_id: String,
    initiator_device_id: String,
    initiator_ed25519: [u8; 32],
    responder_user_id: String,
    responder_device_id: String,
    responder_ed25519: [u8; 32],
    kem_key_id: String,
    kem_last_resort: bool,
    one_time_fallback: bool,
}

impl View {
    fn from_input(v: &Value) -> Option<View> {
        let s = |name: &str| v.get(name).and_then(Value::as_str).map(str::to_owned);
        let b = |name: &str| v.get(name).and_then(Value::as_bool);
        Some(View {
            initiator_user_id: s("initiator_user_id")?,
            initiator_device_id: s("initiator_device_id")?,
            initiator_ed25519: unhex(v, "initiator_ed25519_public")?,
            responder_user_id: s("responder_user_id")?,
            responder_device_id: s("responder_device_id")?,
            responder_ed25519: unhex(v, "responder_ed25519_public")?,
            kem_key_id: s("kem_key_id")?,
            kem_last_resort: b("kem_last_resort")?,
            one_time_fallback: b("one_time_fallback")?,
        })
    }
}

fn refused(reason: &'static str) -> Option<Outcome> {
    Some(Outcome::Refused(reason))
}

/// Runs one exchange from raw inputs, with an optional `mutation` (see the
/// README's "Negative vectors"). `None` means the input itself is malformed.
pub fn exchange(input: &Value, mutation: Option<&Value>) -> Option<Outcome> {
    let kind = mutation
        .map(|m| m.get("kind").and_then(Value::as_str))
        .unwrap_or(Some("none"))?;
    let arg = |name: &str| mutation.and_then(|m| m.get(name));
    let arg_hex32 =
        |name: &str| -> Option<[u8; 32]> { unhex_vec(arg(name)?.as_str()?)?.try_into().ok() };

    let (ika, ikb, base, otk): ([u8; 32], [u8; 32], [u8; 32], [u8; 32]) = (
        unhex(input, "initiator_identity_secret")?,
        unhex(input, "responder_identity_secret")?,
        unhex(input, "base_secret")?,
        unhex(input, "one_time_secret")?,
    );
    let seed: [u8; 64] = unhex(input, "kem_seed")?;
    let m: [u8; 32] = unhex(input, "kem_m")?;
    let (ika_pub, ikb_pub, base_pub, otk_pub) = (
        kat::x25519_public(&ika),
        kat::x25519_public(&ikb),
        kat::x25519_public(&base),
        kat::x25519_public(&otk),
    );
    let ek = kat::kem_public::<DefaultKem>(&seed);

    let a = View::from_input(input)?;
    let mut b = View::from_input(input)?;

    // ---- the initiator: what it sees ---------------------------------------------------
    let mut ek_seen = ek.clone();
    let (mut otk_seen, mut ikb_seen) = (otk_pub, ikb_pub);
    match kind {
        "none"
        | "responder_view"
        | "ciphertext_flip"
        | "ciphertext_length"
        | "responder_sees_base_key"
        | "responder_sees_initiator_identity" => {}
        "initiator_sees_kem_public" => ek_seen = unhex_vec(arg("value")?.as_str()?)?,
        "initiator_sees_one_time_key" => otk_seen = arg_hex32("value")?,
        "initiator_sees_responder_identity" => ikb_seen = arg_hex32("value")?,
        _ => return None,
    }
    if ek_seen.len() != PUBLIC_LEN {
        return refused("encapsulation_key_invalid");
    }
    let Some((ct, ss)) = kat::kem_encaps::<DefaultKem>(&ek_seen, &m) else {
        return refused("encapsulation_key_invalid");
    };
    let Some(dh1) = kat::x25519(&ika, &otk_seen) else {
        return refused("x25519_all_zero");
    };
    let Some(dh2) = kat::x25519(&base, &ikb_seen) else {
        return refused("x25519_all_zero");
    };
    let Some(dh3) = kat::x25519(&base, &otk_seen) else {
        return refused("x25519_all_zero");
    };
    let ctx_a = Transcript {
        initiator: Party {
            user_id: &a.initiator_user_id,
            device_id: &a.initiator_device_id,
            curve25519: &ika_pub,
            ed25519: &a.initiator_ed25519,
        },
        responder: Party {
            user_id: &a.responder_user_id,
            device_id: &a.responder_device_id,
            curve25519: &ikb_seen,
            ed25519: &a.responder_ed25519,
        },
        base_key: &base_pub,
        one_time_key: &otk_seen,
        one_time_fallback: a.one_time_fallback,
        kem_key_id: &a.kem_key_id,
        kem_last_resort: a.kem_last_resort,
        kem_public: &ek_seen,
        kem_ciphertext: &ct,
    }
    .context()
    .ok()?;
    let ss_a: [u8; 32] = ss.as_slice().try_into().ok()?;
    let keys_a = schedule(&dh1, &dh2, &dh3, &ss_a, &ctx_a);

    // ---- the responder: what it sees ---------------------------------------------------
    let mut ct_seen = ct.clone();
    let (mut base_seen, mut ika_seen) = (base_pub, ika_pub);
    match kind {
        "responder_view" => {
            let field = arg("field")?.as_str()?;
            let value = arg("value")?;
            match field {
                "initiator_user_id" => b.initiator_user_id = value.as_str()?.into(),
                "initiator_device_id" => b.initiator_device_id = value.as_str()?.into(),
                "initiator_ed25519_public" => {
                    b.initiator_ed25519 = unhex_vec(value.as_str()?)?.try_into().ok()?
                }
                "responder_user_id" => b.responder_user_id = value.as_str()?.into(),
                "responder_device_id" => b.responder_device_id = value.as_str()?.into(),
                "responder_ed25519_public" => {
                    b.responder_ed25519 = unhex_vec(value.as_str()?)?.try_into().ok()?
                }
                "kem_key_id" => b.kem_key_id = value.as_str()?.into(),
                "kem_last_resort" => b.kem_last_resort = value.as_bool()?,
                "one_time_fallback" => b.one_time_fallback = value.as_bool()?,
                _ => return None,
            }
        }
        "ciphertext_flip" => {
            let i = usize::try_from(arg("byte")?.as_u64()?).ok()?;
            let mask = u8::try_from(arg("mask")?.as_u64()?).ok()?;
            *ct_seen.get_mut(i)? ^= mask;
        }
        "ciphertext_length" => ct_seen.resize(usize::try_from(arg("length")?.as_u64()?).ok()?, 0),
        "responder_sees_base_key" => base_seen = arg_hex32("value")?,
        "responder_sees_initiator_identity" => ika_seen = arg_hex32("value")?,
        _ => {}
    }
    // 9.3
    if ct_seen.len() != CIPHERTEXT_LEN {
        return refused("ciphertext_length");
    }
    // 9.7
    let Some(r1) = kat::x25519(&otk, &ika_seen) else {
        return refused("x25519_all_zero");
    };
    let Some(r2) = kat::x25519(&ikb, &base_seen) else {
        return refused("x25519_all_zero");
    };
    let Some(r3) = kat::x25519(&otk, &base_seen) else {
        return refused("x25519_all_zero");
    };
    // 9.8
    let ss_b: [u8; 32] = kat::kem_decaps_seed::<DefaultKem>(&seed, &ct_seen)?
        .try_into()
        .ok()?;
    let ctx_b = Transcript {
        initiator: Party {
            user_id: &b.initiator_user_id,
            device_id: &b.initiator_device_id,
            curve25519: &ika_seen,
            ed25519: &b.initiator_ed25519,
        },
        responder: Party {
            user_id: &b.responder_user_id,
            device_id: &b.responder_device_id,
            curve25519: &ikb_pub,
            ed25519: &b.responder_ed25519,
        },
        base_key: &base_seen,
        one_time_key: &otk_pub,
        one_time_fallback: b.one_time_fallback,
        kem_key_id: &b.kem_key_id,
        kem_last_resort: b.kem_last_resort,
        kem_public: &ek,
        kem_ciphertext: &ct_seen,
    }
    .context()
    .ok()?;
    let keys_b = schedule(&r1, &r2, &r3, &ss_b, &ctx_b);

    if (*keys_a.root, *keys_a.chain) != (*keys_b.root, *keys_b.chain) {
        return Some(Outcome::KeysDiffer);
    }
    Some(Outcome::Agree(json!({
        "initiator_identity_public": hex(&ika_pub), "responder_identity_public": hex(&ikb_pub), "base_public": hex(&base_pub), "one_time_public": hex(&otk_pub),
        "kem_public_sha256": hex(&Sha256::digest(&ek)), "kem_ciphertext_sha256": hex(&Sha256::digest(&ct)), "kem_shared_secret": hex(&ss_a),
        "dh1": hex(&dh1), "dh2": hex(&dh2), "dh3": hex(&dh3), "context": hex(&ctx_a), "root_key": hex(keys_a.root.as_slice()), "chain_key": hex(keys_a.chain.as_slice()),
    })))
}

/// A positive vector: its input with `out` added. `None` if the input is
/// malformed or the two sides disagree.
pub fn run(input_json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(input_json).ok()?;
    let Outcome::Agree(out) = exchange(&v, None)? else {
        return None;
    };
    let mut full = v.clone();
    full["out"] = out;
    Some(full.to_string())
}

/// A negative vector's outcome code (`refused:<reason>` or `keys_differ`),
/// or `None` if the vector is malformed.
pub fn run_negative(vector_json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(vector_json).ok()?;
    Some(exchange(v.get("input")?, Some(v.get("mutation")?))?.code())
}

/// A low-order Curve25519 point (order 8); X25519 with it is all-zero.
pub const LOW_ORDER_POINT: &str =
    "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800";

/// The negative vectors: one or more for each derivation-level failure of
/// section 10, with the outcome each must have. Built from fixed inputs, so
/// the file is reproducible; `expect` is written here by hand, not computed,
/// and [`negative_vectors`] refuses to emit a case whose computed outcome
/// differs from it.
pub fn negative_vectors() -> Option<Vec<Value>> {
    let base = inputs(100);
    let other = inputs(101);
    let seed: [u8; 64] = unhex(&base, "kem_seed")?;
    let ek = kat::kem_public::<DefaultKem>(&seed);
    let mut modulus = ek.clone();
    modulus[0] = 0xFF;
    modulus[1] |= 0x0F; // first coefficient 0xFFF >= q = 3329
    let s = |k: &str| other.get(k).cloned().unwrap_or(Value::Null);
    let flip = |k: &str| Value::Bool(!base.get(k).and_then(Value::as_bool).unwrap_or(false));
    let view = |field: &str, value: Value| json!({ "kind": "responder_view", "field": field, "value": value });
    let cases: Vec<(&str, &str, Value, &str)> = vec![
        (
            "kem public key fails the modulus check",
            "6.8",
            json!({ "kind": "initiator_sees_kem_public", "value": hex(&modulus) }),
            "refused:encapsulation_key_invalid",
        ),
        (
            "kem public key one byte short",
            "6.8",
            json!({ "kind": "initiator_sees_kem_public", "value": hex(&ek[..PUBLIC_LEN - 1]) }),
            "refused:encapsulation_key_invalid",
        ),
        (
            "kem public key one byte long",
            "6.8",
            json!({ "kind": "initiator_sees_kem_public", "value": hex(&[ek.as_slice(), &[0]].concat()) }),
            "refused:encapsulation_key_invalid",
        ),
        (
            "one-time key is a low-order point",
            "6.9",
            json!({ "kind": "initiator_sees_one_time_key", "value": LOW_ORDER_POINT }),
            "refused:x25519_all_zero",
        ),
        (
            "one-time key is all zero",
            "6.9",
            json!({ "kind": "initiator_sees_one_time_key", "value": "00".repeat(32) }),
            "refused:x25519_all_zero",
        ),
        (
            "responder identity key is a low-order point",
            "6.9",
            json!({ "kind": "initiator_sees_responder_identity", "value": LOW_ORDER_POINT }),
            "refused:x25519_all_zero",
        ),
        (
            "base key is a low-order point",
            "9.7",
            json!({ "kind": "responder_sees_base_key", "value": LOW_ORDER_POINT }),
            "refused:x25519_all_zero",
        ),
        (
            "initiator identity key is a low-order point",
            "9.7",
            json!({ "kind": "responder_sees_initiator_identity", "value": LOW_ORDER_POINT }),
            "refused:x25519_all_zero",
        ),
        (
            "ciphertext one byte short",
            "9.3",
            json!({ "kind": "ciphertext_length", "length": CIPHERTEXT_LEN - 1 }),
            "refused:ciphertext_length",
        ),
        (
            "ciphertext one byte long",
            "9.3",
            json!({ "kind": "ciphertext_length", "length": CIPHERTEXT_LEN + 1 }),
            "refused:ciphertext_length",
        ),
        (
            "ciphertext empty",
            "9.3",
            json!({ "kind": "ciphertext_length", "length": 0 }),
            "refused:ciphertext_length",
        ),
        (
            "ciphertext first byte altered",
            "9.10",
            json!({ "kind": "ciphertext_flip", "byte": 0, "mask": 1 }),
            "keys_differ",
        ),
        (
            "ciphertext last byte altered",
            "9.10",
            json!({ "kind": "ciphertext_flip", "byte": CIPHERTEXT_LEN - 1, "mask": 128 }),
            "keys_differ",
        ),
        (
            "last-resort flag disagrees",
            "9.10",
            view("kem_last_resort", flip("kem_last_resort")),
            "keys_differ",
        ),
        (
            "fallback flag disagrees",
            "9.10",
            view("one_time_fallback", flip("one_time_fallback")),
            "keys_differ",
        ),
        (
            "prekey id altered",
            "9.10",
            view("kem_key_id", s("kem_key_id")),
            "keys_differ",
        ),
        (
            "initiator user id differs",
            "9.10",
            view("initiator_user_id", s("initiator_user_id")),
            "keys_differ",
        ),
        (
            "initiator device id differs",
            "9.10",
            view("initiator_device_id", s("initiator_device_id")),
            "keys_differ",
        ),
        (
            "initiator signing key differs",
            "9.10",
            view("initiator_ed25519_public", s("initiator_ed25519_public")),
            "keys_differ",
        ),
        (
            "responder user id differs",
            "9.10",
            view("responder_user_id", s("responder_user_id")),
            "keys_differ",
        ),
        (
            "responder device id differs",
            "9.10",
            view("responder_device_id", s("responder_device_id")),
            "keys_differ",
        ),
        (
            "responder signing key differs",
            "9.10",
            view("responder_ed25519_public", s("responder_ed25519_public")),
            "keys_differ",
        ),
    ];
    let mut out = Vec::new();
    for (name, step, mutation, expect) in cases {
        let got = exchange(&base, Some(&mutation))?.code();
        if got != expect {
            return None;
        }
        let mut v = Map::new();
        v.insert("name".into(), json!(name));
        v.insert("step".into(), json!(step));
        v.insert("input".into(), base.clone());
        v.insert("mutation".into(), mutation);
        v.insert("expect".into(), json!(expect));
        out.push(Value::Object(v));
    }
    Some(out)
}

// ---- a positive vector through the handshake functions themselves -----------------

/// The message the end-to-end check sends.
pub const END_TO_END_MESSAGE: &str = "end to end";

/// What [`end_to_end`] produced: both sessions as the handshake functions
/// made them, and what the responder read for itself.
pub struct EndToEnd {
    /// The initiator's session, after encrypting [`END_TO_END_MESSAGE`].
    pub outbound: Session,
    /// The responder's session, after decrypting it.
    pub inbound: Session,
    /// The first message.
    pub pre_key: PreKeyMessage,
    /// `CT` as the initiator made it.
    pub kem_ciphertext: Vec<u8>,
    /// The responder's plaintext.
    pub plaintext: Vec<u8>,
    /// `LR` as the responder read it from its own prekey store.
    pub kem_last_resort: bool,
    /// `FB` as the responder derived it from its own account.
    pub one_time_fallback: bool,
    /// The initiator's ratchet seed (not part of a vector; fixed here).
    pub ratchet: [u8; 32],
}

struct Fixed {
    base: Zeroizing<[u8; 32]>,
    m: Zeroizing<[u8; 32]>,
    ratchet: Zeroizing<[u8; 32]>,
}

impl Randomness for Fixed {
    fn base_key(&mut self) -> Result<Curve25519SecretKey, Error> {
        Ok(Curve25519SecretKey::from_slice(&self.base))
    }
    fn kem_m(&mut self) -> Result<Zeroizing<[u8; 32]>, Error> {
        Ok(self.m.clone())
    }
    fn ratchet(&mut self) -> Result<Zeroizing<[u8; 32]>, Error> {
        Ok(self.ratchet.clone())
    }
}

/// An account whose identity key is `identity`, holding `one_time` as a
/// one-time key or as its current fallback key. Built through vodozemac's
/// own pickle format (pinned at 0.12.0), since an account cannot otherwise
/// be given chosen keys.
fn account_with(identity: &[u8; 32], one_time: Option<(&[u8; 32], bool)>) -> Option<Account> {
    let signing: [u8; 32] = Sha256::digest(b"pqolm end-to-end signing key").into();
    account_signing_with(identity, &signing, one_time)
}

/// [`account_with`], with the Ed25519 secret seed chosen too.
fn account_signing_with(
    identity: &[u8; 32],
    signing: &[u8; 32],
    one_time: Option<(&[u8; 32], bool)>,
) -> Option<Account> {
    let (fallback, private) = match one_time {
        Some((k, true)) => (
            json!({ "key": k, "key_id": 0, "published": true }),
            json!({}),
        ),
        Some((k, false)) => (Value::Null, json!({ "0": k })),
        None => (Value::Null, json!({})),
    };
    let pickle = json!({
        "diffie_hellman_key": identity,
        "fallback_keys": { "fallback_key": fallback, "key_id": 1, "previous_fallback_key": null },
        "one_time_keys": { "next_key_id": 1, "private_keys": private, "public_keys": {} },
        "signing_key": { "Normal": signing },
    });
    Some(Account::from_pickle(serde_json::from_value(pickle).ok()?))
}

/// Runs a positive vector's input through the crate's own initiator and
/// responder steps (the code behind [`crate::create_outbound`] and
/// [`crate::create_inbound`]), with the vector's base key, `m`, identity
/// keys, one-time key and prekey seed injected, and returns what they made.
///
/// Two things are substituted, because a vector cannot provide them: the
/// randomness (the base key and `m` from the vector, the ratchet seed fixed
/// here), and the two Ed25519 signing keys, which the vectors give as
/// arbitrary 32-byte values with no secret behind them, so no account or
/// signed device object can carry them; they enter the derivation exactly
/// where the account's and the verified device's keys do. Everything else
/// (which secret meets which public key, the transcript's fields, `LR` from
/// the prekey store, `FB` from the account, the session set-up and the first
/// message) is the shipped code.
pub fn end_to_end(input: &Value) -> Option<EndToEnd> {
    let s = |name: &str| input.get(name).and_then(Value::as_str);
    let b = |name: &str| input.get(name).and_then(Value::as_bool);
    let (ika, ikb, otk): ([u8; 32], [u8; 32], [u8; 32]) = (
        unhex(input, "initiator_identity_secret")?,
        unhex(input, "responder_identity_secret")?,
        unhex(input, "one_time_secret")?,
    );
    let (eda, edb): ([u8; 32], [u8; 32]) = (
        unhex(input, "initiator_ed25519_public")?,
        unhex(input, "responder_ed25519_public")?,
    );
    let seed: [u8; 64] = unhex(input, "kem_seed")?;
    let (kid, lr, fb) = (
        s("kem_key_id")?,
        b("kem_last_resort")?,
        b("one_time_fallback")?,
    );
    let (ua, da, ub, db) = (
        s("initiator_user_id")?,
        s("initiator_device_id")?,
        s("responder_user_id")?,
        s("responder_device_id")?,
    );
    let ratchet: [u8; 32] = Sha256::digest(b"pqolm end-to-end ratchet").into();
    let mut rng = Fixed {
        base: Zeroizing::new(unhex(input, "base_secret")?),
        m: Zeroizing::new(unhex(input, "kem_m")?),
        ratchet: Zeroizing::new(ratchet),
    };

    let alice = account_with(&ika, None)?;
    let bob = account_with(&ikb, Some((&otk, fb)))?;
    let otk_public = Curve25519PublicKey::from(&Curve25519SecretKey::from_slice(&otk));
    let mut store: PrekeyStore = PrekeyStore::new(&bob);
    store.kat_insert(kid, &seed, lr, otk_public);
    let kem_public = DefaultKem::public_from_seed(&seed);

    // The initiator.
    let (bob_ik, alice_ik) = (bob.curve25519_key(), alice.curve25519_key());
    let local = Local {
        user_id: ua,
        device_id: da,
        identity: alice.curve25519_secret_key(),
        identity_public: alice_ik,
        ed25519: eda,
    };
    let responder = Party {
        user_id: ub,
        device_id: db,
        curve25519: bob_ik.as_bytes(),
        ed25519: &edb,
    };
    let claimed = Claimed {
        one_time_key: otk_public,
        one_time_fallback: fb,
        kem_key_id: kid,
        kem_last_resort: lr,
        kem_public: kem_public.as_slice(),
    };
    let (mut outbound, ct) =
        outbound_core::<DefaultKem>(&local, responder, &claimed, &mut rng).ok()?;
    let OlmMessage::PreKey(pre_key) = outbound.encrypt(END_TO_END_MESSAGE).ok()? else {
        return None;
    };

    // The responder.
    let initiator = Party {
        user_id: ua,
        device_id: da,
        curve25519: alice_ik.as_bytes(),
        ed25519: &eda,
    };
    let core = inbound_core(
        &bob,
        edb,
        ub,
        db,
        &store,
        initiator,
        &pre_key,
        kid,
        ct.as_slice(),
    )
    .ok()?;
    Some(EndToEnd {
        outbound,
        inbound: core.session,
        pre_key,
        kem_ciphertext: ct.to_vec(),
        plaintext: core.plaintext.to_vec(),
        kem_last_resort: core.kem_last_resort,
        one_time_fallback: core.one_time_fallback,
        ratchet,
    })
}

// ---- a wrapper vector through the public entry points ------------------------------

/// Runs a wrapper vector ([`wrapper_inputs`]) through the public functions
/// exactly as a client calls them: both accounts carry the vector's
/// identity and Ed25519 keys; the responder signs its device object, its
/// one-time (or fallback) key and its ML-KEM prekey; the initiator verifies
/// them and runs [`crate::create_outbound`]'s steps; the responder runs
/// [`crate::create_inbound`], [`crate::PendingInbound::prepare`] and
/// [`crate::PreparedInbound::commit`] on the initiator's verified device
/// object. Only the initiator's randomness is substituted (the base key and
/// `m` from the vector, the ratchet seed fixed as in [`end_to_end`]).
/// `None` if any step refused, or if a seed does not give the published
/// Ed25519 key.
pub fn through_wrappers(input: &Value) -> Option<EndToEnd> {
    let s = |name: &str| input.get(name).and_then(Value::as_str);
    let b = |name: &str| input.get(name).and_then(Value::as_bool);
    let (ika, ikb, otk): ([u8; 32], [u8; 32], [u8; 32]) = (
        unhex(input, "initiator_identity_secret")?,
        unhex(input, "responder_identity_secret")?,
        unhex(input, "one_time_secret")?,
    );
    let (eda, edb): ([u8; 32], [u8; 32]) = (
        unhex(input, "initiator_ed25519_seed")?,
        unhex(input, "responder_ed25519_seed")?,
    );
    let seed: [u8; 64] = unhex(input, "kem_seed")?;
    let (kid, lr, fb) = (
        s("kem_key_id")?,
        b("kem_last_resort")?,
        b("one_time_fallback")?,
    );
    let (ua, da, ub, db) = (
        s("initiator_user_id")?,
        s("initiator_device_id")?,
        s("responder_user_id")?,
        s("responder_device_id")?,
    );
    let ratchet: [u8; 32] = Sha256::digest(b"pqolm end-to-end ratchet").into();
    let mut rng = Fixed {
        base: Zeroizing::new(unhex(input, "base_secret")?),
        m: Zeroizing::new(unhex(input, "kem_m")?),
        ratchet: Zeroizing::new(ratchet),
    };

    let alice = account_signing_with(&ika, &eda, None)?;
    let mut bob = account_signing_with(&ikb, &edb, Some((&otk, fb)))?;
    let published = |name: &str| unhex::<32>(input, name);
    if Some(*alice.ed25519_key().as_bytes()) != published("initiator_ed25519_public")
        || Some(*bob.ed25519_key().as_bytes()) != published("responder_ed25519_public")
    {
        return None;
    }
    let otk_public = Curve25519PublicKey::from(&Curve25519SecretKey::from_slice(&otk));
    let mut store: PrekeyStore = PrekeyStore::new(&bob);
    store.kat_insert(kid, &seed, lr, otk_public);

    // What each side publishes, signed by its own account.
    let device_object = |a: &Account, user: &str, device: &str| -> Option<String> {
        let o = json!({ "user_id": user, "device_id": device, "algorithms": [ALGORITHM],
            "keys": { format!("curve25519:{device}"): a.curve25519_key().to_base64(), format!("ed25519:{device}"): a.ed25519_key().to_base64() } });
        Some(sign_object(a, user, device, o).ok()?.to_string())
    };
    let bob_device =
        VerifiedDevice::from_signed_json(&device_object(&bob, ub, db)?, ub, db).ok()?;
    let alice_device =
        VerifiedDevice::from_signed_json(&device_object(&alice, ua, da)?, ua, da).ok()?;
    let mut otk_object = json!({ "key": otk_public.to_base64() });
    if fb {
        otk_object["fallback"] = json!(true);
    }
    let otk_object = sign_object(&bob, ub, db, otk_object).ok()?.to_string();
    let kem_object = store.signed_prekey(&bob, ub, db, kid).ok()?
        [format!("{KEM_KEY_ALGORITHM}:{kid}")]
    .to_string();

    // The initiator, from the signed objects.
    let one_time_key = CurveOneTimeKey::from_signed_json(&otk_object, &bob_device).ok()?;
    let kem = KemPrekey::<DefaultKem>::from_signed_json(&kem_object, kid, &bob_device).ok()?;
    let mut o =
        create_outbound_using(&alice, ua, da, &bob_device, &one_time_key, &kem, &mut rng).ok()?;
    let OlmMessage::PreKey(pre_key) = o.session.encrypt(END_TO_END_MESSAGE).ok()? else {
        return None;
    };

    // The responder, through all three phases.
    let pending = create_inbound(
        &bob,
        ub,
        db,
        &store,
        &alice_device,
        &pre_key,
        kid,
        &o.kem_ciphertext,
    )
    .ok()?;
    let prepared = pending.prepare(&bob, &store).ok()?;
    if !prepared.is_current(&bob, &store) {
        return None;
    }
    let inbound = prepared.commit(&mut bob, &mut store).ok()?;
    Some(EndToEnd {
        outbound: o.session,
        inbound: inbound.session,
        pre_key,
        kem_ciphertext: o.kem_ciphertext,
        plaintext: inbound.plaintext.to_vec(),
        kem_last_resort: inbound.record.kem_last_resort,
        one_time_fallback: inbound.record.one_time_fallback,
        ratchet,
    })
}
