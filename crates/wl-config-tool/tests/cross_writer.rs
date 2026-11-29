//! Phase 5 CROSS-WRITER contract (Tier 3) — TEMP directories only.
//!
//! QA-owned, test-only file: it edits no production source, no governance,
//! and never reaches the real `%LOCALAPPDATA%\WhisperLive`.
//!
//! The flow under test, exactly as specified:
//!
//! 1. **Python** `config_manager.save_config` writes `config.json` with a
//!    per-vendor `api_keys_protected` map (2 DPAPI envelopes + 1 `base64:`
//!    fallback) and the legacy `api_key_protected` mirror — with
//!    `LOCALAPPDATA` / `XDG_CONFIG_HOME` pointed at THIS test's temp root.
//! 2. **Rust** `LoadConfig` reads the Python-written file through the public
//!    `ConfigStore`/`PlatformProtector` seam (real DPAPI decrypt).
//! 3. **Rust** `SaveConfig` writes the loaded document to a SECOND temp dir
//!    ("Rust test-dir save" — the production-path guard still applies and
//!    still refuses the production directory, see `save_production_guard`).
//! 4. **Python** `config_manager.load_config` reads the Rust-written file
//!    (again with the env pointed at the temp root).
//!
//! **Invariant:** every envelope (`api_keys_protected` slots AND the legacy
//! `api_key_protected` blob) must be BYTE-IDENTICAL in the Python-written and
//! the Rust-written file, both sides must derive the same plaintext key, and
//! no step may rewrite a file it did not mean to write.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::{CurrentKey, DiscardNotices, LoadConfig, LoadOutcome, SaveConfig};
use wl_domain::{SlotOrigin, Value};
use wl_infra_config::{production_config_directory, ConfigStore};
use wl_protector::PlatformProtector;

/// Synthetic test material — never a real credential.
const SECRET: &str = "cross-writer-secret-material";
const OPENAI_SECRET: &str = "openai-second-vendor-secret";
const GROQ_FALLBACK: &str = "base64:"; // verified prefix; payload below
const ENVELOPE_KIND_COUNT: usize = 3;

// ---------------------------------------------------------------------------
// Isolated temp-dir harness (no third-party crates: binding item 2)
// ---------------------------------------------------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wl-qa-cross-writer-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }

    fn entries(&self, directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .expect("temp dir readable")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Repo root = `<root>/crates/wl-config-tool` → two levels up.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate must live under <root>/crates/<crate>")
        .to_path_buf()
}

/// Separator- and case-insensitive path form for prefix assertions.
fn norm(path: &str) -> String {
    path.replace('/', "\\").to_lowercase()
}

/// Run one Python step with BOTH config-root env variables redirected at the
/// caller's temp root — the real user config can never be resolved.
fn run_python(repo: &Path, temp_root: &Path, script: &str) -> String {
    let mut spawn_errors = Vec::new();
    for interpreter in ["python", "python3"] {
        match Command::new(interpreter)
            .arg("-c")
            .arg(script)
            .current_dir(repo)
            .env("LOCALAPPDATA", temp_root)
            .env("XDG_CONFIG_HOME", temp_root)
            .env("PYTHONIOENCODING", "utf-8")
            .output()
        {
            Ok(output) => {
                // On Windows without Python on PATH, `python` can hit the Store stub (9009).
                if interpreter == "python" && output.status.code() == Some(9009) {
                    spawn_errors.push(format!(
                        "{interpreter}: exited with Windows Store stub status 9009"
                    ));
                    continue;
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success(),
                    "{interpreter} step failed (exit {:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr)
                );
                return stdout.trim().to_owned();
            }
            Err(error) => {
                spawn_errors.push(format!("{interpreter}: {error}"));
            }
        }
    }
    panic!(
        "python or python3 must be installed for the cross-writer contract ({})",
        spawn_errors.join("; ")
    );
}

fn parse_json(text: &str, context: &str) -> Value {
    text.trim()
        .parse()
        .unwrap_or_else(|error| panic!("{context}: stdout is not valid JSON ({error}): {text}"))
}

/// `(vendor, envelope_bytes)` pairs of a JSON secret map, in stored order.
fn envelopes(value: &Value, key: &str) -> Vec<(String, String)> {
    value
        .get(key)
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("{key} must be a JSON object"))
        .iter()
        .map(|(vendor, entry)| {
            (
                vendor.clone(),
                entry
                    .as_str()
                    .unwrap_or_else(|| panic!("{key}[{vendor}] must be a string envelope"))
                    .to_owned(),
            )
        })
        .collect()
}

fn string_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("field `{key}` must be a string"))
}

// Step 1: Python save_config → temp ROOT/WhisperLive/config.json.
const PYTHON_SAVE: &str = r#"
import base64, json, sys
import config_manager as cm

cfg = cm._fresh_defaults()
cfg["provider"] = "custom"
cfg["provider_variant"] = ""
cfg["provider_base_url"] = "http://192.168.1.50:8000/v1"
cfg["model"] = "my-local-model"
cfg["transcription_model"] = ""
if not cm.set_vendor_key(cfg, "custom", "cross-writer-secret-material"):
    sys.exit(2)
if not cm.set_vendor_key(cfg, "openai", "openai-second-vendor-secret"):
    sys.exit(3)
cfg["api_keys_protected"]["groq"] = "base64:" + base64.b64encode(b"groq-fallback-secret").decode("ascii")
if not cm.save_config(cfg):
    sys.exit(4)
raw = json.loads(cm.get_config_path().read_text(encoding="utf-8"))
print(json.dumps({
    "path": str(cm.get_config_path()),
    "provider": raw.get("provider"),
    "provider_variant": raw.get("provider_variant"),
    "provider_base_url": raw.get("provider_base_url"),
    "model": raw.get("model"),
    "transcription_model": raw.get("transcription_model"),
    "slots": raw.get("api_keys_protected"),
    "legacy": raw.get("api_key_protected"),
}))
"#;

// Step 4: Python load_config on the RUST-written file; also proves the load
// performed no rewrite (K8 must stay silent: both secret keys are present).
const PYTHON_LOAD: &str = r#"
import json, sys
import config_manager as cm

path = cm.get_config_path()
before = path.read_bytes()
cfg = cm.load_config()
after = path.read_bytes()
print(json.dumps({
    "path": str(path),
    "file_unchanged_by_load": before == after,
    "api_key": cfg.get("api_key"),
    "provider": cfg.get("provider"),
    "provider_variant": cfg.get("provider_variant"),
    "provider_base_url": cfg.get("provider_base_url"),
    "model": cfg.get("model"),
    "transcription_model": cfg.get("transcription_model"),
    "slots": cfg.get("api_keys_protected"),
}))
"#;

// ---------------------------------------------------------------------------
// The one cross-writer test
// ---------------------------------------------------------------------------

#[test]
fn python_save_rust_read_rust_save_python_load_keeps_envelopes_byte_identical() {
    let dir = TempDir::new("cross-writer");
    let repo = repo_root();
    assert!(
        repo.join("config_manager.py").is_file() && repo.join("providers.py").is_file(),
        "python modules must be importable from the repo root"
    );

    // Safety floor: the temp roots must NOT be the production config dir.
    if let Some(production) = production_config_directory() {
        let production = norm(&production.to_string_lossy());
        assert_ne!(
            production,
            norm(&dir.path.to_string_lossy()),
            "test temp root must never be the production config directory"
        );
    }

    let py_root = dir.path.join("py");
    let rs_root = dir.path.join("rs");
    let py_config_dir = py_root.join("WhisperLive");
    let rs_config_dir = rs_root.join("WhisperLive");

    // ---- Stage 1: Python save_config (env redirected at the temp root) ----
    let saved: Value = parse_json(
        &run_python(&repo, &py_root, PYTHON_SAVE),
        "python save_config output",
    );
    let py_path = string_field(&saved, "path");
    assert!(
        norm(py_path).starts_with(&norm(&py_root.to_string_lossy())),
        "python must write into the TEMP root, never the real user config: {py_path}"
    );
    assert_eq!(
        norm(py_path),
        norm(&py_config_dir.join("config.json").to_string_lossy()),
        "config path is exactly <temp>/WhisperLive/config.json"
    );

    let py_slots = envelopes(&saved, "slots");
    assert_eq!(
        py_slots.len(),
        ENVELOPE_KIND_COUNT,
        "three vendor slots must be written: {py_slots:?}"
    );
    let py_legacy = saved
        .get("legacy")
        .and_then(Value::as_str)
        .expect("legacy blob")
        .to_owned();
    #[cfg(windows)]
    {
        assert!(
            py_legacy.starts_with("dpapi:"),
            "Windows Python must store DPAPI envelopes: {py_legacy:.16}…"
        );
        assert!(
            py_slots
                .iter()
                .any(|(vendor, entry)| vendor == "custom" && entry.starts_with("dpapi:")),
            "the custom active slot must be a DPAPI envelope on Windows"
        );
        assert!(
            py_slots
                .iter()
                .any(|(vendor, entry)| vendor == "openai" && entry.starts_with("dpapi:")),
            "the second vendor slot must be a DPAPI envelope on Windows"
        );
        assert!(
            py_slots
                .iter()
                .any(|(vendor, entry)| vendor == "groq" && entry.starts_with(GROQ_FALLBACK)),
            "the fallback slot must stay a base64: envelope"
        );
    }
    #[cfg(not(windows))]
    {
        assert!(
            py_legacy.starts_with(GROQ_FALLBACK),
            "non-Windows Python must store base64: fallback envelopes: {py_legacy:.16}…"
        );
        for vendor in ["custom", "openai", "groq"] {
            assert!(
                py_slots.iter().any(|(slot_vendor, entry)| {
                    slot_vendor == vendor && entry.starts_with(GROQ_FALLBACK)
                }),
                "non-Windows Python must store base64: for `{vendor}`: {py_slots:?}"
            );
        }
    }
    assert_eq!(
        py_slots
            .iter()
            .find(|(vendor, _)| vendor == "custom")
            .map(|(_, entry)| entry.as_str()),
        Some(py_legacy.as_str()),
        "K4 dual-write: the current slot and the legacy mirror carry the SAME fresh blob"
    );
    let py_file_before_rust = fs::read(py_config_dir.join("config.json")).expect("python file");

    // ---- Stage 2: Rust READ of the Python-written file ----
    let py_store = ConfigStore::for_directory(&py_config_dir);
    let protector = PlatformProtector;
    let notices = DiscardNotices;
    let loaded = LoadConfig::new(&py_store, &protector, &notices).run();
    assert_eq!(
        loaded.outcome,
        LoadOutcome::Canonical,
        "the python-written file must load as canonical"
    );
    assert_eq!(loaded.vendor, "custom", "vendor id derives from the file");
    match &loaded.current_key {
        CurrentKey::Available { plaintext, origin } => {
            assert_eq!(
                plaintext.expose(),
                SECRET,
                "Rust must decrypt the PYTHON-written envelope"
            );
            assert_eq!(
                *origin,
                SlotOrigin::DerivedFromEnvelope,
                "the key came from the stored slot"
            );
        }
        // `CurrentKey` has NO `Debug` (it may hold plaintext) — never format it.
        _ => panic!("the decryptable current slot must be Available"),
    }
    #[cfg(windows)]
    assert_eq!(
        loaded.base64_fallback_count, 1,
        "the groq base64: slot must be counted (D9)"
    );
    #[cfg(not(windows))]
    assert_eq!(
        loaded.base64_fallback_count, 3,
        "all three base64: fallback slots must be counted on non-Windows (D9)"
    );
    let rust_view_slots = envelopes(
        &Value::Object(loaded.document.raw().clone()),
        "api_keys_protected",
    );
    // The document holds the stored bytes verbatim…
    assert_eq!(
        rust_view_slots, py_slots,
        "Rust must READ every envelope byte-identically"
    );
    assert_eq!(
        loaded
            .document
            .get("api_key_protected")
            .and_then(Value::as_str),
        Some(py_legacy.as_str()),
        "Rust must read the legacy mirror byte-identically"
    );

    // ---- Stage 3: Rust SAVE into a SECOND temp dir ----
    let rs_store = ConfigStore::for_directory(&rs_config_dir);
    SaveConfig::new(&rs_store, &protector)
        .run(&loaded)
        .expect("Rust must WRITE config.json through the public API on a test dir");
    let rs_path = rs_config_dir.join("config.json");
    let rs_bytes = fs::read(&rs_path).expect("rust-written file must exist");
    assert_eq!(
        fs::read(py_config_dir.join("config.json")).expect("python file re-read"),
        py_file_before_rust,
        "the Rust READ must never rewrite the Python-written file"
    );
    assert_eq!(
        dir.entries(&rs_config_dir),
        vec!["config.json".to_string()],
        "the atomic writer must leave no temp file behind"
    );

    let rs_text = String::from_utf8(rs_bytes.clone()).expect("rust file must be UTF-8");
    assert!(
        !rs_text.contains(SECRET) && !rs_text.contains(OPENAI_SECRET),
        "no plaintext secret may reach the Rust-written file"
    );
    let rs_json: Value = parse_json(&rs_text, "rust-written config");
    let rs_slots = envelopes(&rs_json, "api_keys_protected");
    let rs_legacy = rs_json
        .get("api_key_protected")
        .and_then(Value::as_str)
        .expect("legacy blob in the rust file")
        .to_owned();

    // ---- THE INVARIANT: envelopes are byte-identical across writers ----
    assert_eq!(
        rs_slots, py_slots,
        "every api_keys_protected envelope must survive Python→Rust BYTE-IDENTICAL"
    );
    assert_eq!(
        rs_legacy, py_legacy,
        "the legacy api_key_protected mirror must survive BYTE-IDENTICAL"
    );

    // Managed provider values also agree across the two writers (M1–M12).
    for field in [
        "provider",
        "provider_variant",
        "provider_base_url",
        "model",
        "transcription_model",
    ] {
        assert_eq!(
            rs_json.get(field),
            saved.get(field),
            "managed field `{field}` must agree across Python and Rust writers"
        );
    }

    // ---- Stage 4: Python load_config on the RUST-written file ----
    let reloaded: Value = parse_json(
        &run_python(&repo, &rs_root, PYTHON_LOAD),
        "python load_config output",
    );
    let reload_path = string_field(&reloaded, "path");
    assert_eq!(
        norm(reload_path),
        norm(&rs_path.to_string_lossy()),
        "python must load the RUST-written file from the temp root"
    );
    assert_eq!(
        reloaded
            .get("file_unchanged_by_load")
            .and_then(Value::as_bool),
        Some(true),
        "python load_config must NOT rewrite the rust-written file (K8 silent)"
    );
    assert_eq!(
        string_field(&reloaded, "api_key"),
        SECRET,
        "both sides must derive the SAME plaintext from the same bytes"
    );
    assert_eq!(
        envelopes(&reloaded, "slots"),
        py_slots,
        "python must read every envelope back byte-identically from the Rust file"
    );
    assert_eq!(
        string_field(&reloaded, "provider"),
        string_field(&saved, "provider")
    );
    assert_eq!(
        string_field(&reloaded, "provider_base_url"),
        string_field(&saved, "provider_base_url"),
        "custom URL survives the cross-writer hop"
    );
    assert_eq!(
        string_field(&reloaded, "model"),
        string_field(&saved, "model"),
        "custom model survives the cross-writer hop"
    );
    assert_eq!(
        fs::read(&rs_path).expect("rust file after python load"),
        rs_bytes,
        "python load must leave the rust-written bytes untouched"
    );
}
