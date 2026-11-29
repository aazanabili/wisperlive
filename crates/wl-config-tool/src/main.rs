//! `wl-config-tool` — the ONLY Phase 1 binary: a headless, read-only CLI
//! (A5 N1 carve-out: not named `shell`, opens no window, zero GUI crates).
//!
//! Subcommands — both strictly read-only (plan binding item 6):
//! * `verify` — print a REDACTED summary (envelope kinds + lengths, counts;
//!   never payload) and exit 0/1/2/3 per load outcome;
//! * `dump`   — print the config as redacted JSON (same redaction rules).
//!
//! There is no `save` subcommand and no code path that writes any file.

use std::process::ExitCode;

use wl_app::{DomainEvent, LoadConfig, LoadOutcome, LoadedConfig, NoticePort};
use wl_domain::StoredEnvelope;
use wl_infra_config::{production_config_directory, ConfigStore};
use wl_protector::PlatformProtector;

const USAGE: &str = "\
usage: wl-config-tool <verify|dump>

  verify   read the production config and print a redacted summary
  dump     print the production config as redacted JSON

Both subcommands are read-only: no configuration file is ever written.
exit codes: 0 ok, 1 unreadable, 2 unusable content, 3 missing, 64 usage";

/// Redacted notice sink: `DomainEvent`'s Debug carries vendor ids and counts
/// only, never bytes (A6 E7) — safe for stderr.
struct StderrNotices;

impl NoticePort for StderrNotices {
    fn notify(&self, event: &DomainEvent) {
        eprintln!("notice: {event:?}");
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let command = match arguments.as_slice() {
        [] => {
            eprintln!("{USAGE}");
            return ExitCode::from(64);
        }
        [only] => only.as_str(),
        _ => {
            eprintln!("error: unexpected arguments\n{USAGE}");
            return ExitCode::from(64);
        }
    };
    match command {
        "verify" | "dump" => run(command),
        "-h" | "--help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        unknown => {
            eprintln!("error: unknown subcommand '{unknown}'\n{USAGE}");
            ExitCode::from(64)
        }
    }
}

fn run(command: &str) -> ExitCode {
    let Some(directory) = production_config_directory() else {
        eprintln!("error: configuration directory unavailable");
        return ExitCode::from(1);
    };
    // Read-only usage: the store is never asked to write, and its write
    // guard would refuse this production directory anyway (binding C1).
    let store = ConfigStore::for_directory(directory);
    let protector = PlatformProtector;
    let notices = StderrNotices;
    let loaded = LoadConfig::new(&store, &protector, &notices).run();
    if command == "dump" {
        print_dump(&loaded)
    } else {
        print_verify(&loaded)
    }
}

fn print_verify(loaded: &LoadedConfig) -> ExitCode {
    let outcome = loaded.outcome;
    let source = source_label(outcome);
    let vendor = &loaded.vendor;
    let needs_rewrite = loaded.needs_rewrite;
    let count = loaded.base64_fallback_count;
    println!("source: {source}");
    println!("vendor: {vendor}");
    println!("needs_rewrite: {needs_rewrite}");
    println!("base64_fallback_count: {count}");
    print_envelope_line(
        "api_key_protected",
        &loaded.document.stored_envelope("api_key_protected"),
    );
    for (slot_vendor, state) in loaded.document.stored_envelope_map("api_keys_protected") {
        let label = format!("slot {slot_vendor}");
        print_envelope_line(&label, &state);
    }
    exit_code(outcome)
}

fn print_envelope_line(label: &str, state: &StoredEnvelope) {
    match state {
        StoredEnvelope::Absent => println!("{label}: absent"),
        StoredEnvelope::InvalidType => println!("{label}: <invalid type>"),
        StoredEnvelope::Present(envelope) => println!("{label}: {envelope}"),
    }
}

fn print_dump(loaded: &LoadedConfig) -> ExitCode {
    match loaded.document.redacted_json() {
        Ok(text) => {
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
            exit_code(loaded.outcome)
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn source_label(outcome: LoadOutcome) -> &'static str {
    match outcome {
        LoadOutcome::Canonical => "canonical",
        LoadOutcome::Legacy => "legacy",
        LoadOutcome::Missing => "defaults (missing)",
        LoadOutcome::ReadFailed => "defaults (unreadable)",
        LoadOutcome::Corrupt => "defaults (corrupt)",
        LoadOutcome::NotAnObject => "defaults (not an object)",
    }
}

fn exit_code(outcome: LoadOutcome) -> ExitCode {
    match outcome {
        LoadOutcome::Canonical | LoadOutcome::Legacy => ExitCode::SUCCESS,
        LoadOutcome::ReadFailed => ExitCode::from(1),
        LoadOutcome::Corrupt | LoadOutcome::NotAnObject => ExitCode::from(2),
        LoadOutcome::Missing => ExitCode::from(3),
    }
}
