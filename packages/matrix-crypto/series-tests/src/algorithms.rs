//! The algorithms the device lists in its signed device keys.

use matrix_sdk_crypto::olm::Account;
use ruma::{device_id, user_id};

fn listed() -> (Account, Vec<String>) {
    let account = Account::with_device_id(user_id!("@alice:localhost"), device_id!("ALICE"));
    let names = account
        .device_keys()
        .algorithms
        .iter()
        .map(|a| a.as_str().to_owned())
        .collect();
    (account, names)
}

#[cfg(feature = "x-hybrid-olm")]
#[test]
fn test_device_keys_list_only_the_hybrid_algorithms() {
    let (account, names) = listed();
    assert_eq!(names, [pqolm::ALGORITHM, pqolm::ROOM_ALGORITHM]);

    // The signed object offers the hybrid session algorithm to the session
    // set-up crate's own device check.
    let json = serde_json::to_string(&account.device_keys()).unwrap();
    pqolm::VerifiedDevice::from_signed_json(&json, "@alice:localhost", "ALICE").unwrap();
}

#[cfg(not(feature = "x-hybrid-olm"))]
#[test]
fn test_device_keys_list_upstreams_algorithms_without_the_feature() {
    let (_, names) = listed();
    assert_eq!(
        names,
        ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"]
    );
    assert!(
        !names
            .iter()
            .any(|n| n == pqolm::ALGORITHM || n == pqolm::ROOM_ALGORITHM)
    );
}
