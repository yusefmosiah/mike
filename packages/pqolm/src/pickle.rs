//! Serde helpers for the crate's pickles: a version tag that refuses any
//! other version, a 64-byte seed that never passes through an unerased heap
//! buffer, base64 public keys, and JSON written into a buffer of exactly the
//! right size so that no reallocation leaves a copy of a secret behind.

use std::fmt;
use std::io;

use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::ser::{SerializeTuple, Serializer};
use serde::{Deserialize, Serialize};
use vodozemac::Curve25519PublicKey;
use zeroize::Zeroizing;

use crate::kem::SEED_LEN;
use crate::Error;

/// A pickle's format version. Serializes as the number `V`; deserializing
/// any other number is an error, never a default.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Version<const V: u32>;

impl<const V: u32> fmt::Debug for Version<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{V}")
    }
}

impl<const V: u32> Serialize for Version<V> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u32(V)
    }
}

impl<'de, const V: u32> Deserialize<'de> for Version<V> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let got = u32::deserialize(d)?;
        if got == V {
            Ok(Version)
        } else {
            Err(de::Error::custom(format_args!(
                "unknown pickle version {got} (this build reads {V})"
            )))
        }
    }
}

/// Reads only the `version` member of a JSON pickle, so that an unknown
/// version is reported as such before the rest is parsed.
pub(crate) fn json_version(json: &str) -> Result<u32, Error> {
    #[derive(Deserialize)]
    struct Peek {
        version: u32,
    }
    serde_json::from_str::<Peek>(json)
        .map(|p| p.version)
        .map_err(|_| Error::Malformed("pickle version"))
}

/// A prekey seed on the heap, at one address for its whole life (moving the
/// box moves a pointer, so a growing map never copies the seed), erased on
/// drop.
pub(crate) type SeedBox = Box<Zeroizing<[u8; SEED_LEN]>>;

/// A new zeroed seed box, filled in place by the caller.
pub(crate) fn seed_box() -> SeedBox {
    Box::new(Zeroizing::new([0u8; SEED_LEN]))
}

/// A copy of `seed` made directly on the heap, with no stack temporary.
pub(crate) fn seed_box_from(seed: &[u8; SEED_LEN]) -> SeedBox {
    let mut b = seed_box();
    b.copy_from_slice(seed);
    b
}

/// Serde for a [`SeedBox`]: a tuple of 64 bytes (a JSON array of numbers),
/// read straight into the box.
pub(crate) mod seed {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(seed: &SeedBox, s: S) -> Result<S::Ok, S::Error> {
        let mut t = s.serialize_tuple(SEED_LEN)?;
        for b in seed.iter() {
            t.serialize_element(b)?;
        }
        t.end()
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SeedBox, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = SeedBox;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{SEED_LEN} bytes")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SeedBox, A::Error> {
                let mut out = seed_box();
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(i, &self))?;
                }
                if seq.next_element::<de::IgnoredAny>()?.is_some() {
                    return Err(de::Error::invalid_length(SEED_LEN + 1, &self));
                }
                Ok(out)
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<SeedBox, E> {
                let v: &[u8; SEED_LEN] = v
                    .try_into()
                    .map_err(|_| E::invalid_length(v.len(), &self))?;
                Ok(seed_box_from(v))
            }
        }
        d.deserialize_tuple(SEED_LEN, V)
    }
}

/// Serde for a Curve25519 public key as unpadded base64.
pub(crate) mod curve_b64 {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        k: &Curve25519PublicKey,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.serialize_str(&k.to_base64())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Curve25519PublicKey, D::Error> {
        let s = String::deserialize(d)?;
        Curve25519PublicKey::from_base64(&s).map_err(de::Error::custom)
    }
}

/// Serde for a replay record: the sorted 32-byte entries concatenated, as
/// one unpadded base64 string (public values: hashes of `EK_A ‖ CT`).
pub(crate) mod replay {
    use super::*;
    use crate::MAX_REPLAY_RECORD;

    pub(crate) fn serialize<S: Serializer>(entries: &[[u8; 32]], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&vodozemac::base64_encode(entries.concat()))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<[u8; 32]>, D::Error> {
        let s = String::deserialize(d)?;
        let bytes = strict_b64(&s).ok_or_else(|| de::Error::custom("replay record encoding"))?;
        if !bytes.len().is_multiple_of(32) || bytes.len() / 32 > MAX_REPLAY_RECORD {
            return Err(de::Error::custom("replay record length"));
        }
        let (chunks, _) = bytes.as_chunks::<32>();
        let entries: Vec<[u8; 32]> = chunks.to_vec();
        // Canonical: strictly increasing, so no entry is repeated.
        if entries.windows(2).any(|w| w[0] >= w[1]) {
            return Err(de::Error::custom("replay record order"));
        }
        Ok(entries)
    }
}

/// Serde for a replay record kept outside the pickle or inline: absent
/// (`None`), or present as in [`replay`].
pub(crate) mod replay_opt {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        entries: &Option<Vec<[u8; 32]>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match entries {
            Some(e) => replay::serialize(e, s),
            None => s.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Vec<[u8; 32]>>, D::Error> {
        #[derive(Deserialize)]
        struct Inner(#[serde(with = "replay")] Vec<[u8; 32]>);
        Ok(Option::<Inner>::deserialize(d)?.map(|i| i.0))
    }
}

/// Unpadded base64 in its one canonical spelling: vodozemac's decoder also
/// takes `=` padding, which the stored form never has, so the value must
/// encode back to exactly the input.
fn strict_b64(s: &str) -> Option<Vec<u8>> {
    vodozemac::base64_decode(s)
        .ok()
        .filter(|b| vodozemac::base64_encode(b) == s)
}

fn fixed_b64<const N: usize, E: de::Error>(s: &str) -> Result<[u8; N], E> {
    strict_b64(s)
        .and_then(|b| <[u8; N]>::try_from(b.as_slice()).ok())
        .ok_or_else(|| E::custom(format_args!("{N}-byte value")))
}

/// Serde for a list of 16-byte write ids, each as unpadded base64. The
/// length is checked by the store when it loads.
pub(crate) mod write_ids {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(ids: &[[u8; 16]], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(ids.iter().map(vodozemac::base64_encode))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<[u8; 16]>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<[u8; 16]>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "at most {} write ids", crate::store::WRITE_HISTORY)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(s) = seq.next_element::<String>()? {
                    // Bounded while reading: a long list is refused here.
                    if out.len() == crate::store::WRITE_HISTORY {
                        return Err(de::Error::invalid_length(out.len() + 1, &self));
                    }
                    out.push(fixed_b64::<16, A::Error>(&s)?);
                }
                Ok(out)
            }
        }
        d.deserialize_seq(V)
    }
}

/// Serde for a 32-byte public value as unpadded base64.
pub(crate) mod b64_32 {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&vodozemac::base64_encode(v))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        fixed_b64::<32, D::Error>(&String::deserialize(d)?)
    }
}

/// A 32-byte secret read from a JSON array of numbers straight into an
/// erased-on-drop box (the account pickle's form of a Curve25519 secret).
pub(crate) struct Secret32(pub(crate) Box<Zeroizing<[u8; 32]>>);

impl<'de> Deserialize<'de> for Secret32 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Secret32;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "32 bytes")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Secret32, A::Error> {
                let mut out = Box::new(Zeroizing::new([0u8; 32]));
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(i, &self))?;
                }
                if seq.next_element::<de::IgnoredAny>()?.is_some() {
                    return Err(de::Error::invalid_length(33, &self));
                }
                Ok(Secret32(out))
            }
        }
        d.deserialize_tuple(32, V)
    }
}

struct Count(usize);

impl io::Write for Count {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// JSON of a value that holds secrets: measured first, then written into a
/// buffer allocated at exactly that size, so the buffer never grows (growing
/// would leave an unerased copy behind), and erased on drop.
pub(crate) fn to_secret_json<T: Serialize>(value: &T) -> Result<Zeroizing<String>, Error> {
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_err(|_| Error::Malformed("pickle"))?;
    let mut buf = Zeroizing::new(Vec::with_capacity(count.0));
    serde_json::to_writer(&mut *buf, value).map_err(|_| Error::Malformed("pickle"))?;
    let bytes = std::mem::take(&mut *buf);
    // serde_json writes UTF-8 only; the Vec moves into the String unchanged.
    String::from_utf8(bytes).map(Zeroizing::new).map_err(|e| {
        drop(Zeroizing::new(e.into_bytes()));
        Error::Malformed("pickle")
    })
}

/// SHA-256 of a value's JSON, streamed: no buffer of the serialization is
/// kept. Used to notice that state changed between two calls.
pub(crate) struct DigestWriter(pub(crate) sha2::Sha256);

impl io::Write for DigestWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        sha2::Digest::update(&mut self.0, buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
