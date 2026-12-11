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

pub use prekeys::Prekeys;
pub use session::{create_outbound, record_fits};

/// One-time or fallback key objects by key id, as `/keys/claim` and
/// `/keys/upload` carry them.
pub type Keys = std::collections::BTreeMap<
    ruma::OwnedOneTimeKeyId,
    ruma::serde::Raw<ruma::encryption::OneTimeKey>,
>;
