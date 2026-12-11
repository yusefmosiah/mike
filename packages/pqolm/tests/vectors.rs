//! The committed handshake vectors: positive vectors made by this crate and by
//! the Go implementation, recomputed here; negative vectors with their
//! expected outcomes; and the vector printed in SPEC.md section 14.
use pqolm::vectors::{
    inputs, negative_vectors, run, run_negative, wrapper_inputs, INPUT_FIELDS, WRAPPER_INPUT_FIELDS,
};
use serde_json::Value;

fn load(rel: &str) -> Vec<Value> {
    let path = format!("{}/vectors/handshake/{rel}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")))
        .unwrap()
}

fn recompute(file: &str) -> usize {
    let vs = load(file);
    let fields = INPUT_FIELDS.len()
        + if file == "wrappers.json" {
            WRAPPER_INPUT_FIELDS.len()
        } else {
            0
        };
    for (i, v) in vs.iter().enumerate() {
        let mut input = v.clone();
        input.as_object_mut().unwrap().remove("out");
        assert_eq!(
            input.as_object().unwrap().len(),
            fields,
            "{file} vector {i} input fields"
        );
        let got: Value = serde_json::from_str(
            &run(&input.to_string()).unwrap_or_else(|| panic!("{file} vector {i} refused")),
        )
        .unwrap();
        assert_eq!(got["out"], v["out"], "{file} vector {i}");
    }
    vs.len()
}

#[test]
fn rust_made_vectors_recompute() {
    assert_eq!(recompute("rust.json"), 8);
}

#[test]
fn go_made_vectors_recompute() {
    assert_eq!(recompute("go.json"), 8);
}

#[test]
fn rust_made_vectors_are_reproducible_from_their_fixed_inputs() {
    let file = load("rust.json");
    for (i, v) in file.iter().enumerate() {
        let fresh: Value =
            serde_json::from_str(&run(&inputs(i as u32).to_string()).unwrap()).unwrap();
        assert_eq!(&fresh, v, "vector {i}");
    }
}

#[test]
fn wrapper_vectors_recompute_and_are_reproducible_from_their_fixed_inputs() {
    assert_eq!(recompute("wrappers.json"), 8);
    for (i, v) in load("wrappers.json").iter().enumerate() {
        let fresh: Value =
            serde_json::from_str(&run(&wrapper_inputs(i as u32).to_string()).unwrap()).unwrap();
        assert_eq!(&fresh, v, "vector {i}");
    }
}

#[test]
fn the_vectors_cover_all_four_flag_combinations() {
    for file in ["rust.json", "go.json", "wrappers.json"] {
        let mut seen = std::collections::HashSet::new();
        for v in load(file) {
            seen.insert((
                v["kem_last_resort"].as_bool().unwrap(),
                v["one_time_fallback"].as_bool().unwrap(),
            ));
        }
        assert_eq!(seen.len(), 4, "{file}");
    }
}

#[test]
fn negative_vectors_have_their_expected_outcomes() {
    let vs = load("negative.json");
    for v in &vs {
        let expect = v["expect"].as_str().unwrap();
        assert_ne!(expect, "keys_agree");
        assert_eq!(
            run_negative(&v.to_string()).as_deref(),
            Some(expect),
            "{}",
            v["name"]
        );
    }
    assert_eq!(vs.len(), 22);
    // The committed file is exactly what the generator makes.
    assert_eq!(
        serde_json::to_value(negative_vectors().unwrap()).unwrap(),
        serde_json::to_value(&vs).unwrap()
    );
}

#[test]
fn the_specifications_printed_vector_is_vector_1() {
    let spec = std::fs::read_to_string(format!("{}/SPEC.md", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let v = &load("rust.json")[1];
    let out = &v["out"];
    for name in [
        "root_key",
        "chain_key",
        "dh1",
        "dh2",
        "dh3",
        "kem_shared_secret",
        "kem_ciphertext_sha256",
        "kem_public_sha256",
    ] {
        let want = format!("{name} = {}", out[name].as_str().unwrap());
        assert!(spec.contains(&want), "SPEC.md lacks `{want}`");
    }
    // The context is printed in lines of 64 hex digits.
    let ctx = out["context"].as_str().unwrap();
    let printed: String = spec
        .split("context =\n")
        .nth(1)
        .unwrap()
        .lines()
        .take_while(|l| l.starts_with("  "))
        .map(str::trim)
        .collect();
    assert_eq!(printed, ctx);
}

#[test]
fn every_vector_secret_is_in_the_secret_scan_allowlist() {
    // The repository's secret scan (gitleaks, .gitleaks.toml) flags hex values
    // under these names; each published vector value must be allowlisted
    // exactly, so a regenerated vector file fails here, not in CI's scan.
    const FLAGGED: &[&str] = &[
        "initiator_identity_secret",
        "responder_identity_secret",
        "base_secret",
        "one_time_secret",
        "kem_shared_secret",
        "root_key",
        "chain_key",
    ];
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    match x.as_str() {
                        Some(s) if FLAGGED.contains(&k.as_str()) => out.push(s.to_owned()),
                        _ => walk(x, out),
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let allow = std::fs::read_to_string(format!(
        "{}/../../.gitleaks.toml",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let mut values = Vec::new();
    for file in ["rust.json", "go.json", "negative.json", "wrappers.json"] {
        walk(&Value::Array(load(file)), &mut values);
    }
    assert!(values.len() >= 100);
    for v in values {
        assert!(
            allow.contains(&format!("'''^{v}$'''")),
            "{v} is not in .gitleaks.toml"
        );
    }
}
