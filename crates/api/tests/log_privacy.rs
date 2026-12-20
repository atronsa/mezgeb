//! No PII or secrets in logs (step 3.09 §5, ADR-0031).
//!
//! An automated scan of every `tracing::{info,warn,error,debug,trace}!` call in
//! the service source: none may log a request body, an authentication header, a
//! token or credential, or obvious PII (an email or a card number). The access
//! log is deliberately built from a method, a route pattern (never a raw path
//! with ids), a status, a latency, a request id and an opaque client id — this
//! test fails the moment a log line is added that could carry a secret.

use std::path::{Path, PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Substrings that must never appear inside a logging macro's arguments. Lower
/// case; the scan lower-cases the call text first. Kept tight to avoid false
/// positives: these name request payloads, credentials and PII, none of which
/// the service logs today.
const FORBIDDEN: &[&str] = &[
    "password",
    "client_secret",
    "secret =", // a field literally named `secret` (not the word "secret")
    "secret=",
    "bearer",
    "authorization",
    "private_key",
    "body =", // a request/response body
    "body=",
    "email",
    "card_number",
    "cardnumber",
    "pan =",
    "pan=",
    "cvv",
    "api_key",
];

#[test]
fn no_logging_call_carries_a_secret_or_pii() -> TestResult {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rust_files(&src, &mut files)?;
    assert!(!files.is_empty(), "found no source to scan under {src:?}");

    let mut offences = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file)?;
        for call in logging_calls(&text) {
            let lower = call.to_ascii_lowercase();
            for needle in FORBIDDEN {
                if lower.contains(needle) {
                    offences.push(format!(
                        "{}: a logging call mentions {needle:?}: {}",
                        file.display(),
                        call.replace('\n', " ").trim()
                    ));
                }
            }
        }
    }

    assert!(
        offences.is_empty(),
        "logging must never carry a secret or PII:\n{}",
        offences.join("\n")
    );
    Ok(())
}

fn collect_rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_rust_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// The argument text of every `tracing::<level>!(...)` call, with full-line
/// comments removed and parentheses balanced across lines.
fn logging_calls(src: &str) -> Vec<String> {
    let cleaned: String = src
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut calls = Vec::new();
    let mut search_from = 0;
    while let Some(rel) = cleaned[search_from..].find("tracing::") {
        let anchor = search_from + rel;
        let Some(open_rel) = cleaned[anchor..].find('(') else {
            break;
        };
        let open = anchor + open_rel;
        let mut depth = 0i32;
        let mut end = open;
        for (k, c) in cleaned[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + k;
                        break;
                    }
                }
                _ => {}
            }
        }
        calls.push(cleaned[open..=end].to_string());
        search_from = end + 1;
    }
    calls
}
