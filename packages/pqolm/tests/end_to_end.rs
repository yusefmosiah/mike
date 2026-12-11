//! Every positive handshake vector (Rust-made and Go-made) run through the
//! crate's own initiator and responder steps, with the vector's randomness
//! and keys injected (`pqolm::vectors::end_to_end`), and compared with the
//! published bytes. The wrapper vectors (`wrappers.json`, real Ed25519 keys)
//! run through the public entry points themselves, signed objects and all
//! (`pqolm::vectors::through_wrappers`).
//!
//! The published root and chain keys are checked by building reference Olm
//! sessions from them with vodozemac directly and requiring the sessions the
//! handshake functions made to be identical, pickle for pickle, after the
//! same first message. A mistake in which value goes where that the vector
//! derivation and the handshake functions shared would not survive this:
//! here the handshake functions are checked against the vector bytes, not
//! against the vector derivation.
use pqolm::vectors::{end_to_end, through_wrappers, EndToEnd, END_TO_END_MESSAGE};
use serde_json::Value;
use sha2::{Digest, Sha256};
use vodozemac::olm::{OlmMessage, Session, SessionConfig, SessionKeys};
use vodozemac::Curve25519PublicKey;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex32(v: &Value, name: &str) -> [u8; 32] {
    let s = v[name].as_str().unwrap();
    let bytes: Vec<u8> = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect();
    bytes.try_into().unwrap()
}

fn pickled(s: &Session) -> String {
    serde_json::to_string(&s.pickle()).unwrap()
}

fn check(file: &str) -> Vec<(bool, bool)> {
    check_with(file, end_to_end)
}

fn check_with(file: &str, runner: fn(&Value) -> Option<EndToEnd>) -> Vec<(bool, bool)> {
    let path = format!("{}/vectors/handshake/{file}", env!("CARGO_MANIFEST_DIR"));
    let vectors: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut combos = Vec::new();
    for (i, v) in vectors.iter().enumerate() {
        let out = &v["out"];
        let (lr, fb) = (
            v["kem_last_resort"].as_bool().unwrap(),
            v["one_time_fallback"].as_bool().unwrap(),
        );
        let e = runner(v).unwrap_or_else(|| panic!("{file} vector {i}: refused"));

        // What the responder read for itself, and the first message.
        assert_eq!(
            (e.kem_last_resort, e.one_time_fallback),
            (lr, fb),
            "{file} vector {i}: the responder's own LR and FB"
        );
        assert_eq!(e.plaintext, END_TO_END_MESSAGE.as_bytes());

        // Public values on the wire, against the published bytes.
        assert_eq!(
            hex(e.pre_key.base_key().as_bytes()),
            out["base_public"].as_str().unwrap(),
            "{file} vector {i}: EK_A"
        );
        assert_eq!(
            hex(e.pre_key.identity_key().as_bytes()),
            out["initiator_identity_public"].as_str().unwrap()
        );
        assert_eq!(
            hex(e.pre_key.one_time_key().as_bytes()),
            out["one_time_public"].as_str().unwrap()
        );
        assert_eq!(
            hex(&Sha256::digest(&e.kem_ciphertext)),
            out["kem_ciphertext_sha256"].as_str().unwrap(),
            "{file} vector {i}: CT"
        );

        // The published root and chain keys, as sessions.
        let (root, chain) = (unhex32(out, "root_key"), unhex32(out, "chain_key"));
        let keys = SessionKeys {
            identity_key: Curve25519PublicKey::from_bytes(unhex32(
                out,
                "initiator_identity_public",
            )),
            base_key: Curve25519PublicKey::from_bytes(unhex32(out, "base_public")),
            one_time_key: Curve25519PublicKey::from_bytes(unhex32(out, "one_time_public")),
        };
        let mut sender = Session::from_root_key_material(
            SessionConfig::version_2(),
            keys,
            &root,
            &chain,
            &e.ratchet,
        );
        let reference = sender.encrypt(END_TO_END_MESSAGE).unwrap();
        assert_eq!(
            reference,
            OlmMessage::PreKey(e.pre_key.clone()),
            "{file} vector {i}: the first message"
        );
        assert_eq!(
            pickled(&e.outbound),
            pickled(&sender),
            "{file} vector {i}: the initiator's session"
        );
        let mut receiver = Session::from_root_key_material_inbound(
            SessionConfig::version_2(),
            e.pre_key.session_keys(),
            &root,
            &chain,
            e.pre_key.message().ratchet_key(),
        );
        receiver
            .decrypt(&OlmMessage::PreKey(e.pre_key.clone()))
            .unwrap();
        assert_eq!(
            pickled(&e.inbound),
            pickled(&receiver),
            "{file} vector {i}: the responder's session"
        );
        combos.push((lr, fb));
    }
    combos
}

fn all_four(mut combos: Vec<(bool, bool)>) {
    combos.sort();
    combos.dedup();
    assert_eq!(
        combos,
        vec![(false, false), (false, true), (true, false), (true, true)]
    );
}

#[test]
fn rust_made_vectors_through_the_handshake_functions() {
    let combos = check("rust.json");
    assert_eq!(combos.len(), 8);
    all_four(combos);
}

#[test]
fn go_made_vectors_through_the_handshake_functions() {
    let combos = check("go.json");
    assert_eq!(combos.len(), 8);
    all_four(combos);
}

#[test]
fn wrapper_vectors_through_the_public_entry_points() {
    // Real Ed25519 keys: signed device, one-time and prekey objects, then
    // create_outbound and create_inbound, prepare, commit, compared with
    // sessions built from the published root and chain keys (checked by the
    // Go implementation too, in verify.sh).
    let combos = check_with("wrappers.json", through_wrappers);
    assert_eq!(combos.len(), 8);
    all_four(combos);
}

#[test]
fn a_wrapper_vector_with_a_wrong_ed25519_seed_is_refused() {
    let path = format!(
        "{}/vectors/handshake/wrappers.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let vectors: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for name in ["initiator_ed25519_seed", "responder_ed25519_seed"] {
        let mut v = vectors[0].clone();
        let mut seed = unhex32(&v, name);
        seed[0] ^= 1;
        v[name] = Value::String(hex(&seed));
        assert!(through_wrappers(&v).is_none(), "{name}");
    }
}

#[test]
fn a_changed_published_key_is_noticed() {
    // The comparison is not vacuous: one bit of the published root key, and
    // the sessions differ.
    let path = format!("{}/vectors/handshake/rust.json", env!("CARGO_MANIFEST_DIR"));
    let vectors: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let v = &vectors[3];
    let e = end_to_end(v).unwrap();
    let mut root = unhex32(&v["out"], "root_key");
    root[0] ^= 1;
    let keys = e.pre_key.session_keys();
    let sender = Session::from_root_key_material(
        SessionConfig::version_2(),
        keys,
        &root,
        &unhex32(&v["out"], "chain_key"),
        &e.ratchet,
    );
    let mut reference = sender;
    reference.encrypt(END_TO_END_MESSAGE).unwrap();
    assert_ne!(pickled(&e.outbound), pickled(&reference));
}
