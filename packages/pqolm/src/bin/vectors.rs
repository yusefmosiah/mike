//! Handshake vector tool (built with `--features kat`).
//!
//! ```text
//! vectors gen <n>            n positive vectors from fixed inputs, as a JSON array
//! vectors gen-wrappers <n>   n positive vectors with real Ed25519 keys and their
//!                            seeds, for the public entry points, as a JSON array
//! vectors gen-negative       the negative vectors, as a JSON array
//! vectors check <file>       recompute a file of positive vectors (any implementation's)
//! vectors check-negative <file>
//! ```
use std::process::ExitCode;

use serde_json::Value;

fn read(path: &str) -> Result<Vec<Value>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))
}

fn run(args: &[String]) -> Result<(), String> {
    let pretty = |v: &Vec<Value>| serde_json::to_string_pretty(v).map_err(|e| e.to_string());
    match (args.get(1).map(String::as_str), args.get(2)) {
        (Some("gen"), Some(n)) => {
            let n: u32 = n.parse().map_err(|_| "n must be a number")?;
            let mut out = Vec::new();
            for i in 0..n {
                let v = pqolm::vectors::run(&pqolm::vectors::inputs(i).to_string())
                    .ok_or(format!("vector {i} refused"))?;
                out.push(serde_json::from_str(&v).map_err(|e| e.to_string())?);
            }
            println!("{}", pretty(&out)?);
        }
        (Some("gen-wrappers"), Some(n)) => {
            let n: u32 = n.parse().map_err(|_| "n must be a number")?;
            let mut out = Vec::new();
            for i in 0..n {
                let input = pqolm::vectors::wrapper_inputs(i);
                let v = pqolm::vectors::run(&input.to_string())
                    .ok_or(format!("wrapper vector {i} refused"))?;
                let v: Value = serde_json::from_str(&v).map_err(|e| e.to_string())?;
                pqolm::vectors::through_wrappers(&v)
                    .ok_or(format!("wrapper vector {i} refused by the entry points"))?;
                out.push(v);
            }
            println!("{}", pretty(&out)?);
        }
        (Some("gen-negative"), None) => println!(
            "{}",
            pretty(
                &pqolm::vectors::negative_vectors()
                    .ok_or("a negative case did not have its expected outcome")?
            )?
        ),
        (Some("check"), Some(path)) => {
            let vs = read(path)?;
            for (i, x) in vs.iter().enumerate() {
                let mut input = x.clone();
                input.as_object_mut().ok_or("not an object")?.remove("out");
                let got: Value = serde_json::from_str(
                    &pqolm::vectors::run(&input.to_string())
                        .ok_or(format!("vector {i} refused"))?,
                )
                .map_err(|e| e.to_string())?;
                if got["out"] != x["out"] {
                    return Err(format!("vector {i} differs"));
                }
            }
            println!(
                "rust: {} of {} handshake vectors recomputed and equal ({path})",
                vs.len(),
                vs.len()
            );
        }
        (Some("check-negative"), Some(path)) => {
            let vs = read(path)?;
            for (i, x) in vs.iter().enumerate() {
                let got = pqolm::vectors::run_negative(&x.to_string())
                    .ok_or(format!("negative vector {i} malformed"))?;
                if Some(got.as_str()) != x["expect"].as_str() {
                    return Err(format!(
                        "negative vector {i} ({}): got {got}, want {}",
                        x["name"], x["expect"]
                    ));
                }
            }
            println!(
                "rust: {} of {} negative vectors had their expected outcome ({path})",
                vs.len(),
                vs.len()
            );
        }
        _ => {
            return Err(
                "usage: vectors gen <n> | gen-wrappers <n> | gen-negative | check <file> | check-negative <file>"
                    .into(),
            )
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
