//! Name neutrality: every protocol label, algorithm name, event field, HKDF
//! info string and stored key context is free of any product or brand name.
use pqolm::*;

/// Names that must never appear in a wire or key label: the product's
/// current and earlier names. The installed product name is a per-install
/// setting (packages/brand/brand.json), so it and its website's host name are
/// read at test time and checked too.
const FORBIDDEN: &[&str] = &["mike", "choir"];

fn installed_brand_names() -> Vec<String> {
    let path = format!("{}/../brand/brand.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let v: serde_json::Value = serde_json::from_str(&text).expect("brand.json is JSON");
    let mut out = vec![v["name"].as_str().expect("brand name").to_lowercase()];
    // The slug, and every name the product had before a rename
    // (docs/renaming.md).
    if let Some(slug) = v["slug"].as_str() {
        out.push(slug.to_lowercase());
    }
    for former in v["formerNames"].as_array().into_iter().flatten() {
        if let Some(name) = former.as_str() {
            out.push(name.to_lowercase());
        }
    }
    if let Some(host) = v["website"]
        .as_str()
        .and_then(|w| w.split("://").nth(1))
        .and_then(|h| h.split(['.', '/']).next())
    {
        out.push(host.to_lowercase());
    }
    out
}

#[test]
fn wire_and_key_labels_name_no_product() {
    let mut forbidden: Vec<String> = FORBIDDEN.iter().map(|s| s.to_string()).collect();
    forbidden.extend(installed_brand_names());
    for label in WIRE_NAMES {
        let lower = label.to_lowercase();
        for word in &forbidden {
            assert!(
                !lower.contains(word.as_str()),
                "label {label:?} contains {word:?}"
            );
        }
        assert!(label.is_ascii(), "{label:?}");
    }
}

#[test]
fn the_guard_rejects_a_branded_label() {
    // The check itself must bite: a label carrying a forbidden name is caught.
    let mut forbidden: Vec<String> = FORBIDDEN.iter().map(|s| s.to_string()).collect();
    forbidden.extend(installed_brand_names());
    for bad in [
        "x.mike-olm.v1",
        "x.Choir.mlkem768",
        &format!("x.{}.kem", installed_brand_names()[0]),
    ] {
        assert!(
            forbidden
                .iter()
                .any(|w| bad.to_lowercase().contains(w.as_str())),
            "{bad}"
        );
    }
}

/// String constants in src/ that are not wire names, public or private:
/// the known-answer build's test message and test point, the salt of the
/// replay digest's key (a stored-format label, pinned in store.rs's unit
/// tests), and an error detail. Checked by the guard like the rest.
const NOT_ON_THE_WIRE: &[&str] = &[
    "END_TO_END_MESSAGE",
    "LOW_ORDER_POINT",
    "REPLAY_DIGEST_LABEL",
    "WHAT",
];

#[test]
fn the_guard_covers_every_label_constant() {
    // Every `pub const ...: &str` in lib.rs is a wire name and must be in
    // WIRE_NAMES; any other string constant in src/, public or not, must be
    // named in NOT_ON_THE_WIRE.
    let mut forbidden: Vec<String> = FORBIDDEN.iter().map(|s| s.to_string()).collect();
    forbidden.extend(installed_brand_names());
    let dir = format!("{}/src", env!("CARGO_MANIFEST_DIR"));
    let mut in_lib = 0;
    let mut elsewhere = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap();
        for line in src.lines().map(str::trim_start).filter(|l| {
            ["pub const ", "pub(crate) const ", "const "]
                .iter()
                .any(|p| l.starts_with(p))
                && (l.contains(": &str") || l.contains(": &'static str"))
        }) {
            let public = line.starts_with("pub const ");
            let name = line
                .split("const ")
                .nth(1)
                .unwrap()
                .split(':')
                .next()
                .unwrap();
            if public && path.ends_with("lib.rs") {
                in_lib += 1;
                let value = line.split('"').nth(1).unwrap();
                assert!(
                    WIRE_NAMES.contains(&value),
                    "{value:?} is not in WIRE_NAMES"
                );
            } else {
                elsewhere.push(name.to_owned());
                assert!(
                    NOT_ON_THE_WIRE.contains(&name),
                    "{}: {name} is a new string constant",
                    path.display()
                );
            }
            for word in &forbidden {
                assert!(!line.to_lowercase().contains(word.as_str()), "{line}");
            }
        }
    }
    assert!(in_lib >= 6, "{in_lib}");
    assert!(
        elsewhere.iter().any(|n| n == "REPLAY_DIGEST_LABEL"),
        "the scan sees private constants: {elsewhere:?}"
    );
}

#[test]
fn vector_field_names_name_no_product() {
    // The vector files' member names (string-array constants, which the
    // `&str` scan above does not see), and every member name in the
    // committed vector files.
    let mut forbidden: Vec<String> = FORBIDDEN.iter().map(|s| s.to_string()).collect();
    forbidden.extend(installed_brand_names());
    let mut names: Vec<String> = vectors::INPUT_FIELDS
        .iter()
        .chain(vectors::WRAPPER_INPUT_FIELDS)
        .map(|s| s.to_string())
        .collect();
    for file in ["rust.json", "go.json", "negative.json", "wrappers.json"] {
        let path = format!("{}/vectors/handshake/{file}", env!("CARGO_MANIFEST_DIR"));
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        keys(&v, &mut names);
    }
    assert!(names.len() > 30);
    for name in names {
        for word in &forbidden {
            assert!(!name.to_lowercase().contains(word.as_str()), "{name}");
        }
    }
}

fn keys(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                out.push(k.clone());
                keys(x, out);
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| keys(x, out)),
        _ => {}
    }
}

#[test]
fn stored_forms_name_no_product() {
    // The pickles' and the session record's member names come from Rust
    // field names, not string literals, so they are checked here as stored.
    let mut forbidden: Vec<String> = FORBIDDEN.iter().map(|s| s.to_string()).collect();
    forbidden.extend(installed_brand_names());
    let mut acct = vodozemac::olm::Account::new();
    let mut store: PrekeyStore = PrekeyStore::new(&acct);
    store.generate_one_time_prekey(0).unwrap();
    store.rotate_reusable_keys(&mut acct, 0).unwrap();
    store.rotate_reusable_keys(&mut acct, 1).unwrap();
    let device: serde_json::Value =
        serde_json::from_str(&pickle_device(&acct, &store).to_json().unwrap()).unwrap();
    let mut names = Vec::new();
    keys(&device["prekeys"], &mut names);
    names.push("version".into());
    let record = SessionRecord::from_json(&serde_json::json!({
        "algorithm": ALGORITHM, "role": "initiator", "kem_key_id": "k", "kem_last_resort": true,
        "one_time_fallback": false, "peer_user_id": "@a:x", "peer_device_id": "A",
        "peer_curve25519": acct.curve25519_key().to_base64(), "peer_ed25519": acct.ed25519_key().to_base64(),
    }))
    .unwrap();
    keys(&serde_json::to_value(&record).unwrap(), &mut names);
    assert!(
        names.contains(&"last_resort".to_owned()) && names.contains(&"peer_ed25519".to_owned())
    );
    for name in names {
        for word in &forbidden {
            assert!(!name.to_lowercase().contains(word.as_str()), "{name}");
        }
    }
}

#[test]
fn the_labels_are_the_revision_3_names() {
    assert_eq!(ALGORITHM, "x.olm-mlkem768.v3");
    assert_eq!(LABEL, "x.olm-mlkem768.v3 root and chain");
    assert_eq!(LABEL.len(), 32);
    assert_eq!(KEM_KEY_ALGORITHM, "x.mlkem768");
    assert_eq!(ROOM_ALGORITHM, "x.megolm.v1.aes-sha2.olm-mlkem768");
    assert_eq!(KEM_CONTENT_FIELD, "x.kem");
    assert!(LABEL.starts_with(ALGORITHM));
}

#[test]
fn no_source_string_names_a_product() {
    // Every string the crate can put on the wire or into a stored record is a
    // literal in src/: none may carry a forbidden name (comments excepted).
    let mut forbidden: Vec<String> = FORBIDDEN.iter().map(|s| s.to_string()).collect();
    forbidden.extend(installed_brand_names());
    let dir = format!("{}/src", env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![];
    for entry in std::fs::read_dir(&dir)
        .unwrap()
        .chain(std::fs::read_dir(format!("{dir}/bin")).unwrap())
    {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
    assert!(files.len() >= 8, "{files:?}");
    for path in files {
        for (n, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
            let code = line.split("//").next().unwrap().to_lowercase();
            for word in &forbidden {
                assert!(
                    !code.contains(word.as_str()),
                    "{}:{} names {word:?}",
                    path.display(),
                    n + 1
                );
            }
        }
    }
}
