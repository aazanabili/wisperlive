//! A6 §8.7 — architecture gate for the pure live core (proposal a6-live
//! §7/§8; Tier 3, QA-owned).
//!
//! `crates/wl-domain/src/live/**` is the ONLY place the live reducer, the
//! LA-2 step, and the live policy helpers may live: it must import no
//! application layer, no I/O, no clock, no thread, and no SDK, and it must
//! keep the §7 size/panic budgets. This suite reads the sources as TEXT
//! (test-only `std::fs`) — it compiles no production file and edits none.

use std::fs;
use std::path::PathBuf;

/// §8.7 forbidden tokens — checked against CODE lines only (doc comments
/// may legitimately mention `wl_app` as prose).
const FORBIDDEN_CODE_TOKENS: &[&str] = &[
    "std::time",
    "std::fs",
    "std::io",
    "std::net",
    "std::thread",
    "std::process",
    "std::env",
    "std::sync::mpsc",
    "wl_app",
    "reqwest",
    "tokio",
    "ureq",
    "hyper",
];

/// §7 size budget: every live module stays within 350 lines.
const MAX_FILE_LINES: usize = 350;
/// §7 panic budget: the pure core carries zero `unwrap`/`expect`.
const PANIC_TOKENS: &[&str] = &[".unwrap()", ".expect("];

fn live_sources() -> Vec<(String, String)> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("live");
    let mut sources = fs::read_dir(&directory)
        .expect("the live module directory must exist")
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "rs"))
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let source = fs::read_to_string(entry.path()).expect("readable source");
            (name, source)
        })
        .collect::<Vec<_>>();
    sources.sort();
    assert!(!sources.is_empty(), "live/ must contain modules to gate");
    sources
}

/// The same lines with `//` comments removed (line + doc comments in this
/// module tree are all `//`-prefixed; no block comment or `//` string
/// literal exists under `live/`).
fn code_only(source: &str) -> String {
    source
        .lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn live_core_imports_no_io_clock_thread_or_application_layer_code() {
    let mut gated = 0_usize;
    for (name, source) in live_sources() {
        let code = code_only(&source);
        for token in FORBIDDEN_CODE_TOKENS {
            assert!(
                !code.contains(token),
                "{name} must stay pure: found `{token}` in non-comment code"
            );
        }
        for token in PANIC_TOKENS {
            assert!(
                !code.contains(token),
                "{name} violates the §7 no-panic budget: found `{token}`"
            );
        }
        gated += 1;
    }
    assert!(
        gated >= 4,
        "expected machine/la2/policy/mod, gated {gated} files"
    );
}

#[test]
fn every_live_module_stays_within_the_350_line_budget() {
    for (name, source) in live_sources() {
        let lines = source.lines().count();
        assert!(
            lines <= MAX_FILE_LINES,
            "{name} is {lines} lines — over the §7 budget of {MAX_FILE_LINES}"
        );
        assert!(lines > 0, "{name} must not be empty");
    }
}
