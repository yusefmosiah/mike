//! Tests of the matrix-sdk-crypto patch series (see `Cargo.toml` and the
//! package README), against matrix-sdk-crypto's public API and its `testing`
//! helpers. Each test runs with the `x-hybrid-olm` feature off, on, or both,
//! as its `cfg` says; `verify.sh` names every one it expects.

#[cfg(test)]
mod algorithms;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod classical;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod dehydration;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod faulty_store;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod hybrid_room;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod initiator;
#[cfg(test)]
mod offon;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod prekeys;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod refusals;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod responder;
#[cfg(test)]
mod room;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod session_record;
#[cfg(test)]
mod to_device;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod upstream_format_store;
#[cfg(all(test, feature = "x-hybrid-olm"))]
mod trust;
