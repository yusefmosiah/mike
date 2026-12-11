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

#[test]
fn the_guard_covers_every_label_constant() {
    // Every `pub const ...: &str` in lib.rs is a wire name and must be in WIRE_NAMES.
    let src =
        std::fs::read_to_string(format!("{}/src/lib.rs", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let consts: Vec<&str> = src
        .lines()
        .filter(|l| l.starts_with("pub const ") && l.contains(": &str ="))
        .collect();
    assert!(consts.len() >= 6, "{consts:?}");
    for line in consts {
        let value = line.split('"').nth(1).unwrap();
        assert!(
            WIRE_NAMES.contains(&value),
            "{value:?} is not in WIRE_NAMES"
        );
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
