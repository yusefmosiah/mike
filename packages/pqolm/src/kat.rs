//! Known-answer entry points, built only with the `kat` feature: raw secrets
//! in, every value out. For the standard's vectors and the handshake vectors;
//! a shipped build leaves the feature off, because these take caller-chosen
//! encapsulation randomness and import expanded decapsulation keys, both of
//! which section 3 forbids in the handshake.

#[allow(deprecated)] // the expanded-key format exists here only for the standard's vectors
use ml_kem::ExpandedKeyEncoding;
use ml_kem::{DecapsulationKey768, FromSeed, KeyExport, MlKem768};
use vodozemac::{Curve25519PublicKey, Curve25519SecretKey};

use crate::kem::{DefaultKem, Kem, CIPHERTEXT_LEN, SEED_LEN};

/// The X25519 public key of a secret.
pub fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    Curve25519PublicKey::from(&Curve25519SecretKey::from_slice(secret)).to_bytes()
}

/// `X25519(secret, public)`, or `None` for the all-zero result.
pub fn x25519(secret: &[u8; 32], public: &[u8; 32]) -> Option<[u8; 32]> {
    Curve25519SecretKey::from_slice(secret)
        .diffie_hellman(&Curve25519PublicKey::from_bytes(*public))
        .map(|s| s.to_bytes())
}

/// The encapsulation key for a seed, through the [`Kem`] trait.
pub fn kem_public<K: Kem>(seed: &[u8; SEED_LEN]) -> Vec<u8> {
    K::public_from_seed(seed).to_vec()
}

/// `(ciphertext, shared secret)` through the [`Kem`] trait, or `None` if the
/// key fails the input check.
pub fn kem_encaps<K: Kem>(public: &[u8], m: &[u8; 32]) -> Option<(Vec<u8>, Vec<u8>)> {
    K::encapsulate(public, m).map(|(c, k)| (c.to_vec(), k.to_vec()))
}

/// Decapsulation from a seed through the [`Kem`] trait; `None` only if the
/// ciphertext has the wrong length.
pub fn kem_decaps_seed<K: Kem>(seed: &[u8; SEED_LEN], ciphertext: &[u8]) -> Option<Vec<u8>> {
    let ct: &[u8; CIPHERTEXT_LEN] = ciphertext.try_into().ok()?;
    Some(K::decapsulate(seed, ct).to_vec())
}

/// `(encapsulation key, expanded decapsulation key)` for a seed `d || z`,
/// from the shipped implementation (the expanded form is that crate's; the
/// handshake never uses it).
#[allow(deprecated)]
pub fn kem_keygen_expanded(seed: &[u8; SEED_LEN]) -> (Vec<u8>, Vec<u8>) {
    let (dk, ek) = MlKem768::from_seed(&(*seed).into());
    debug_assert_eq!(
        ek.to_bytes().as_slice(),
        DefaultKem::public_from_seed(seed).as_slice()
    );
    (ek.to_bytes().to_vec(), dk.to_expanded_bytes().to_vec())
}

/// Decapsulation with an imported expanded key, from the shipped
/// implementation; `None` if the key or the ciphertext fails its check.
/// Not used by the handshake.
#[allow(deprecated)]
pub fn kem_decaps_expanded(expanded: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
    use ml_kem::kem::Decapsulate;
    let dk = DecapsulationKey768::from_expanded_bytes(&expanded.try_into().ok()?).ok()?;
    dk.decapsulate_slice(ciphertext).ok().map(|s| s.to_vec())
}
