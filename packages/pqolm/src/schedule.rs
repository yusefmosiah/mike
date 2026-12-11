//! The key derivation (section 7).
//!
//! ```text
//! ikm  = 0xFF x 32 || DH1 || DH2 || DH3 || SS
//! salt = 0x00 x 32
//! info = LP(LABEL)
//!      || LP(U_A) || LP(D_A) || IK_A || SK_A
//!      || LP(U_B) || LP(D_B) || IK_B || SK_B
//!      || EK_A || OTK_B || FB
//!      || LP("x.mlkem768") || LP(kid) || LR
//!      || SHA256(PQPK_B) || SHA256(CT)
//! (root key, chain key) = HKDF-SHA-256(salt, ikm, info, 64 bytes)
//! ```

use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{Error, KEM_KEY_ALGORITHM, LABEL};

/// One side of the exchange, as bound into the key derivation.
#[derive(Debug, Clone, Copy)]
pub struct Party<'a> {
    /// The user id (UTF-8).
    pub user_id: &'a str,
    /// The device id (UTF-8).
    pub device_id: &'a str,
    /// `IK`, the Curve25519 identity key.
    pub curve25519: &'a [u8; 32],
    /// `SK`, the Ed25519 signing key.
    pub ed25519: &'a [u8; 32],
}

/// Every public value of one exchange, in the order the derivation binds it.
/// Party A is always the initiator.
#[derive(Debug, Clone, Copy)]
pub struct Transcript<'a> {
    /// Party A.
    pub initiator: Party<'a>,
    /// Party B.
    pub responder: Party<'a>,
    /// `EK_A`.
    pub base_key: &'a [u8; 32],
    /// `OTK_B`.
    pub one_time_key: &'a [u8; 32],
    /// `FB`: `OTK_B` is a fallback key.
    pub one_time_fallback: bool,
    /// `kid`.
    pub kem_key_id: &'a str,
    /// `LR`: the ML-KEM prekey is a last-resort prekey.
    pub kem_last_resort: bool,
    /// `PQPK_B`, the 1,184-byte encapsulation key.
    pub kem_public: &'a [u8],
    /// `CT`, the 1,088-byte ciphertext.
    pub kem_ciphertext: &'a [u8],
}

fn lp(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Error> {
    let len = u16::try_from(bytes.len()).map_err(|_| Error::FieldTooLong)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

impl Transcript<'_> {
    /// The HKDF `info`. Every field is of fixed length or behind `LP`, so two
    /// different lists of values never give the same bytes. Refuses a field
    /// that `LP` cannot carry.
    pub fn context(&self) -> Result<Vec<u8>, Error> {
        let mut c = Vec::with_capacity(512);
        lp(&mut c, LABEL.as_bytes())?;
        for p in [&self.initiator, &self.responder] {
            lp(&mut c, p.user_id.as_bytes())?;
            lp(&mut c, p.device_id.as_bytes())?;
            c.extend_from_slice(p.curve25519);
            c.extend_from_slice(p.ed25519);
        }
        c.extend_from_slice(self.base_key);
        c.extend_from_slice(self.one_time_key);
        c.push(u8::from(self.one_time_fallback));
        lp(&mut c, KEM_KEY_ALGORITHM.as_bytes())?;
        lp(&mut c, self.kem_key_id.as_bytes())?;
        c.push(u8::from(self.kem_last_resort));
        c.extend_from_slice(&Sha256::digest(self.kem_public));
        c.extend_from_slice(&Sha256::digest(self.kem_ciphertext));
        Ok(c)
    }
}

/// The root key and chain key, erased on drop.
pub struct RootAndChain {
    /// `out[0:32]`.
    pub root: Zeroizing<[u8; 32]>,
    /// `out[32:64]`.
    pub chain: Zeroizing<[u8; 32]>,
}

/// `HKDF-SHA-256(salt = 0x00 x 32, ikm = 0xFF x 32 || DH1 || DH2 || DH3 || SS,
/// info = context, 64 bytes)`.
pub fn schedule(
    dh1: &[u8; 32],
    dh2: &[u8; 32],
    dh3: &[u8; 32],
    kem_secret: &[u8; 32],
    context: &[u8],
) -> RootAndChain {
    let mut ikm = Zeroizing::new([0u8; 160]);
    ikm[..32].fill(0xFF);
    ikm[32..64].copy_from_slice(dh1);
    ikm[64..96].copy_from_slice(dh2);
    ikm[96..128].copy_from_slice(dh3);
    ikm[128..].copy_from_slice(kem_secret);
    let hk = Hkdf::<Sha256>::new(Some(&[0u8; 32]), ikm.as_slice());
    let mut okm = Zeroizing::new([0u8; 64]);
    // 64 bytes is far below HKDF-SHA-256's limit of 255 x 32: this cannot fail.
    if hk.expand(context, okm.as_mut()).is_err() {
        unreachable!("HKDF-SHA-256 can always produce 64 bytes");
    }
    let (mut root, mut chain) = (Zeroizing::new([0u8; 32]), Zeroizing::new([0u8; 32]));
    root.copy_from_slice(&okm[..32]);
    chain.copy_from_slice(&okm[32..]);
    RootAndChain { root, chain }
}
