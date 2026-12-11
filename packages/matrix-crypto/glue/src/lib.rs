//! The hybrid Olm session set-up's glue to matrix-sdk-crypto (its
//! `x-hybrid-olm` feature): everything that needs no crate-private type of
//! matrix-sdk-crypto, so that the patch series against it stays a set of
//! thin call sites.
//!
//! - [`claims`]: the two key claims a hybrid session needs, and how their
//!   answers pair.
//! - [`prekeys`]: the ML-KEM prekeys' side of an Olm account.
//! - [`create_outbound`]: a session from what the two claims returned.
//! - [`responder`]: a first message folded into the sync's one write, the
//!   device that sent it, and the stores' compare-and-swap.
//!
//! Every check of a key, a signature or a message is `pqolm`'s.

pub mod claims;
pub mod prekeys;
pub mod responder;
mod session;
#[doc(hidden)]
pub mod testing;

pub use pqolm::ROOM_ALGORITHM;
pub use prekeys::Prekeys;
pub use session::{create_outbound, record_fits};

/// `notice`, an `m.room_key.withheld` event, read as Megolm v1's when its
/// content names the hybrid room algorithm: a hybrid room's notice is Megolm
/// v1's under the hybrid name, and this is how its code reaches the
/// undecryptable event's information. Any other notice comes back as it is.
pub fn withheld_as_megolm_v1<T>(notice: &T) -> T
where
    T: serde::Serialize + serde::de::DeserializeOwned + Clone,
{
    let Ok(mut json) = serde_json::to_value(notice) else {
        return notice.clone();
    };
    if json["content"]["algorithm"] != ROOM_ALGORITHM {
        return notice.clone();
    }
    json["content"]["algorithm"] = "m.megolm.v1.aes-sha2".into();
    serde_json::from_value(json).unwrap_or_else(|_| notice.clone())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn test_a_hybrid_notice_reads_as_megolm_v1_and_others_are_left() {
        let notice = |algorithm: &str| {
            json!({ "type": "m.room_key.withheld", "sender": "@a:localhost",
                "content": { "algorithm": algorithm, "code": "m.unverified" } })
        };
        let read: Value = withheld_as_megolm_v1(&notice(ROOM_ALGORITHM));
        assert_eq!(read, notice("m.megolm.v1.aes-sha2"));
        for other in ["m.megolm.v1.aes-sha2", "org.example.other"] {
            assert_eq!(withheld_as_megolm_v1(&notice(other)), notice(other));
        }
    }
}

/// One-time or fallback key objects by key id, as `/keys/claim` and
/// `/keys/upload` carry them.
pub type Keys = std::collections::BTreeMap<
    ruma::OwnedOneTimeKeyId,
    ruma::serde::Raw<ruma::encryption::OneTimeKey>,
>;
