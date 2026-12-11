//! NIST ACVP (FIPS 203) and Wycheproof ML-KEM-768 vectors against the KEM this
//! build uses. Key generation, encapsulation and seed decapsulation go through
//! the `Kem` trait the handshake calls; the expanded-key vectors (a format the
//! handshake never stores) go to the shipped implementation directly.
use pqolm::kat::{kem_decaps_expanded, kem_keygen_expanded};
use pqolm::kem::DefaultKem;
use serde_json::Value;

fn kem_keygen(seed: &[u8; 64]) -> (Vec<u8>, Vec<u8>) {
    let (ek, dk) = kem_keygen_expanded(seed);
    assert_eq!(
        ek,
        pqolm::kat::kem_public::<DefaultKem>(seed),
        "the trait and the expanded form agree"
    );
    (ek, dk)
}
fn kem_encaps(public: &[u8], m: &[u8; 32]) -> Option<(Vec<u8>, Vec<u8>)> {
    pqolm::kat::kem_encaps::<DefaultKem>(public, m)
}
fn kem_decaps_seed(seed: &[u8; 64], c: &[u8]) -> Option<Vec<u8>> {
    pqolm::kat::kem_decaps_seed::<DefaultKem>(seed, c)
}

fn load(rel: &str) -> Value {
    let path = format!("{}/vectors/{rel}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .unwrap()
}
fn h(v: &Value, name: &str) -> Vec<u8> {
    let s = v[name].as_str().unwrap_or("");
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}
fn groups<'a>(f: &'a Value, set: &str) -> Vec<&'a Value> {
    f["testGroups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|g| g["parameterSet"] == set)
        .collect()
}

#[test]
fn nist_acvp_keygen() {
    let f = load("nist/key-gen.json");
    let mut n = 0;
    for g in groups(&f, "ML-KEM-768") {
        for t in g["tests"].as_array().unwrap() {
            let seed: [u8; 64] = [h(t, "d"), h(t, "z")].concat().try_into().unwrap();
            let (ek, dk) = kem_keygen(&seed);
            assert_eq!(ek, h(t, "ek"), "tcId {}", t["tcId"]);
            assert_eq!(dk, h(t, "dk"), "tcId {}", t["tcId"]);
            n += 1;
        }
    }
    println!("nist keygen: {n} passed");
    assert_eq!(n, 25);
}

#[test]
fn nist_acvp_encap_decap_and_key_checks() {
    let f = load("nist/encap-decap.json");
    let (mut enc, mut dec, mut ekc, mut dkc) = (0, 0, 0, 0);
    for g in groups(&f, "ML-KEM-768") {
        for t in g["tests"].as_array().unwrap() {
            let id = &t["tcId"];
            match g["function"].as_str().unwrap() {
                "encapsulation" => {
                    let (c, k) =
                        kem_encaps(&h(t, "ek"), &h(t, "m").try_into().unwrap()).expect("valid key");
                    assert_eq!((c, k), (h(t, "c"), h(t, "k")), "tcId {id}");
                    enc += 1;
                }
                "decapsulation" => {
                    // The expected k is given for modified ciphertexts too: implicit rejection.
                    assert_eq!(
                        kem_decaps_expanded(&h(t, "dk"), &h(t, "c")).expect("valid key"),
                        h(t, "k"),
                        "tcId {id}"
                    );
                    dec += 1;
                }
                "encapsulationKeyCheck" => {
                    assert_eq!(
                        kem_encaps(&h(t, "ek"), &[0u8; 32]).is_some(),
                        t["testPassed"].as_bool().unwrap(),
                        "tcId {id} {}",
                        t["reason"]
                    );
                    ekc += 1;
                }
                "decapsulationKeyCheck" => {
                    assert_eq!(
                        kem_decaps_expanded(&h(t, "dk"), &[0u8; 1088]).is_some(),
                        t["testPassed"].as_bool().unwrap(),
                        "tcId {id} {}",
                        t["reason"]
                    );
                    dkc += 1;
                }
                other => panic!("unknown function {other}"),
            }
        }
    }
    println!("nist: encapsulation {enc}, decapsulation {dec}, encapsulation key check {ekc}, decapsulation key check {dkc}");
    assert_eq!((enc, dec, ekc, dkc), (25, 10, 10, 10));
}

#[test]
fn wycheproof_768() {
    let (mut valid, mut invalid) = (0, 0);
    // Seed in, ciphertext in, K out (implicit rejection included).
    for g in load("wycheproof/mlkem_768_test.json")["testGroups"]
        .as_array()
        .unwrap()
    {
        for t in g["tests"].as_array().unwrap() {
            let ok = t["result"] == "valid";
            let seed: Result<[u8; 64], _> = h(t, "seed").try_into();
            let got = seed.ok().and_then(|s| {
                let (ek, _) = kem_keygen(&s);
                if ok {
                    assert_eq!(ek, h(t, "ek"), "tcId {}", t["tcId"]);
                }
                kem_decaps_seed(&s, &h(t, "c"))
            });
            if ok {
                assert_eq!(got.expect("valid"), h(t, "K"), "tcId {}", t["tcId"]);
                valid += 1;
            } else {
                assert!(got.is_none(), "tcId {} should be refused", t["tcId"]);
                invalid += 1;
            }
        }
    }
    // Key generation from a seed.
    for g in load("wycheproof/mlkem_768_keygen_seed_test.json")["testGroups"]
        .as_array()
        .unwrap()
    {
        for t in g["tests"].as_array().unwrap() {
            let (ek, dk) = kem_keygen(&h(t, "seed").try_into().unwrap());
            assert_eq!((ek, dk), (h(t, "ek"), h(t, "dk")), "tcId {}", t["tcId"]);
            valid += 1;
        }
    }
    // Encapsulation with a given m; invalid keys must be refused.
    for g in load("wycheproof/mlkem_768_encaps_test.json")["testGroups"]
        .as_array()
        .unwrap()
    {
        for t in g["tests"].as_array().unwrap() {
            let m: Result<[u8; 32], _> = h(t, "m").try_into();
            let got = m.ok().and_then(|m| kem_encaps(&h(t, "ek"), &m));
            if t["result"] == "valid" {
                assert_eq!(
                    got.expect("valid"),
                    (h(t, "c"), h(t, "K")),
                    "tcId {}",
                    t["tcId"]
                );
                valid += 1;
            } else {
                assert!(got.is_none(), "tcId {} should be refused", t["tcId"]);
                invalid += 1;
            }
        }
    }
    // Expanded decapsulation keys with validation (not a format the handshake stores).
    for g in load("wycheproof/mlkem_768_semi_expanded_decaps_test.json")["testGroups"]
        .as_array()
        .unwrap()
    {
        for t in g["tests"].as_array().unwrap() {
            let got = kem_decaps_expanded(&h(t, "dk"), &h(t, "c"));
            if t["result"] == "valid" {
                assert_eq!(got.expect("valid"), h(t, "K"), "tcId {}", t["tcId"]);
                valid += 1;
            } else {
                assert!(got.is_none(), "tcId {} should be refused", t["tcId"]);
                invalid += 1;
            }
        }
    }
    println!(
        "wycheproof ML-KEM-768: {valid} valid vectors matched, {invalid} invalid vectors refused"
    );
    assert_eq!(valid + invalid, 201 + 100 + 265 + 9);
}
