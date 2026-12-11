//! The ML-KEM-768 interface the handshake uses, and the implementation it
//! ships with.
//!
//! The handshake never names a KEM crate: it calls [`Kem`]. Replacing the
//! implementation is one new `impl Kem` and the [`DefaultKem`] alias; nothing
//! in the handshake changes, and because a prekey's secret is stored as the
//! standard's 64-byte seed (`d || z`) and nothing else, no stored key needs
//! migrating. The standard's vectors run against whatever implements this
//! trait (`tests/kem_vectors.rs`).

use ml_kem::{
    kem::{Decapsulate, FromSeed, KeyExport, TryKeyInit},
    EncapsulationKey768, MlKem768,
};
use zeroize::Zeroizing;

/// Encapsulation key length (FIPS 203, ML-KEM-768).
pub const PUBLIC_LEN: usize = 1184;
/// Ciphertext length (FIPS 203, ML-KEM-768).
pub const CIPHERTEXT_LEN: usize = 1088;
/// Key-generation seed length, `d || z`.
pub const SEED_LEN: usize = 64;

/// A 64-byte key-generation seed, erased on drop.
pub type Seed = Zeroizing<[u8; SEED_LEN]>;
/// A 32-byte shared secret, erased on drop.
pub type SharedSecret = Zeroizing<[u8; 32]>;

/// ML-KEM-768 as FIPS 203 defines it, over byte strings.
///
/// Implementations MUST be the standard's algorithms: the vectors in
/// `vectors/nist` and `vectors/wycheproof` are the check.
pub trait Kem {
    /// The encapsulation key for a seed `d || z` (`ML-KEM.KeyGen_internal`).
    fn public_from_seed(seed: &[u8; SEED_LEN]) -> Box<[u8; PUBLIC_LEN]>;

    /// The encapsulation-key check of FIPS 203 section 7.2 (length and
    /// modulus). `true` only if the key may be encapsulated to.
    fn check_public(public: &[u8]) -> bool;

    /// `ML-KEM.Encaps_internal(ek, m)`: `None` if the key fails
    /// [`Kem::check_public`]. The handshake passes fresh random `m`.
    fn encapsulate(
        public: &[u8],
        m: &[u8; 32],
    ) -> Option<(Box<[u8; CIPHERTEXT_LEN]>, SharedSecret)>;

    /// `ML-KEM.Decaps` with the key made from `seed`. Implicit rejection: a
    /// ciphertext that does not decrypt yields a pseudorandom secret, never
    /// an error.
    fn decapsulate(seed: &[u8; SEED_LEN], ciphertext: &[u8; CIPHERTEXT_LEN]) -> SharedSecret;
}

/// The implementation in the build: RustCrypto `ml-kem` 0.3.7.
pub struct RustCryptoMlKem768;

/// The KEM the handshake uses. Swap the implementation here.
pub type DefaultKem = RustCryptoMlKem768;

impl Kem for RustCryptoMlKem768 {
    fn public_from_seed(seed: &[u8; SEED_LEN]) -> Box<[u8; PUBLIC_LEN]> {
        let seed = Zeroizing::new((*seed).into());
        let (_dk, ek) = MlKem768::from_seed(&seed);
        let mut out = Box::new([0u8; PUBLIC_LEN]);
        out.copy_from_slice(ek.to_bytes().as_slice());
        out
    }

    fn check_public(public: &[u8]) -> bool {
        public.len() == PUBLIC_LEN && EncapsulationKey768::new_from_slice(public).is_ok()
    }

    fn encapsulate(
        public: &[u8],
        m: &[u8; 32],
    ) -> Option<(Box<[u8; CIPHERTEXT_LEN]>, SharedSecret)> {
        if public.len() != PUBLIC_LEN {
            return None;
        }
        let ek = EncapsulationKey768::new_from_slice(public).ok()?;
        let m = Zeroizing::new((*m).into());
        let (ct, ss) = ek.encapsulate_deterministic(&m);
        let mut ciphertext = Box::new([0u8; CIPHERTEXT_LEN]);
        ciphertext.copy_from_slice(ct.as_slice());
        let mut secret = Zeroizing::new([0u8; 32]);
        secret.copy_from_slice(Zeroizing::new(ss).as_slice());
        Some((ciphertext, secret))
    }

    fn decapsulate(seed: &[u8; SEED_LEN], ciphertext: &[u8; CIPHERTEXT_LEN]) -> SharedSecret {
        let seed = Zeroizing::new((*seed).into());
        let (dk, _ek) = MlKem768::from_seed(&seed);
        let mut secret = Zeroizing::new([0u8; 32]);
        // A ciphertext of the right length always decapsulates (implicit
        // rejection); the length is fixed by the type.
        let ss = dk.decapsulate(&(*ciphertext).into());
        secret.copy_from_slice(Zeroizing::new(ss).as_slice());
        secret
    }
}
