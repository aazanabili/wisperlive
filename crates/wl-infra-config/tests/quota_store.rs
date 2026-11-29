//! Phase 25 — `quota_state.json` atomic persistence, production-dir guard,
//! Python <-> Rust schema v1 interop, and D11 cleanliness tests (temp dirs only).
//!
//! QA-owned, test-only file: edits no production source, no manifest, and
//! never writes to the real `%LOCALAPPDATA%\WhisperLive` directory.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::{load_quota_ledger, save_quota_ledger, QuotaStorePort, SaveError, StoreError};
use wl_domain::quota::{
    billable_units, charge, check_admission, empty_ledger, engine_paused, mark_exhausted,
    record_vendor_usage, remaining, EngineQuota, QuotaLedger, QuotaWindow, GROQ_BILL_FLOOR_S,
    SCHEMA_VERSION, WINDOW_DAY, WINDOW_MINUTE, WINDOW_REQUESTS,
};
use wl_domain::{ConfigDocument, ParsedConfig, Value};
use wl_infra_config::{
    production_config_directory, production_quota_path, QuotaStore, CONFIG_SUBDIR, QUOTA_FILE,
};

/// Serializes every test in this binary that mutates process env vars OR
/// exercises `QuotaStore::write_atomic` / `save_quota_ledger` (which resolve
/// `production_config_directory()` from live env vars on every write).
static ENV_LOCK: Mutex<()> = Mutex::new(());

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
            "wl-qa-quota-store-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }

    fn quota_path(&self) -> PathBuf {
        self.path.join(QUOTA_FILE)
    }

    fn write_raw(&self, bytes: &[u8]) {
        fs::write(self.quota_path(), bytes).expect("quota_state.json written");
    }

    fn read_raw(&self) -> Vec<u8> {
        fs::read(self.quota_path()).expect("quota_state.json must exist")
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.path)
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

struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn redirect(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var(key).ok();
        let text = value.to_str().expect("redirect path must be UTF-8");
        std::env::set_var(key, text);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(previous) => std::env::set_var(self.key, previous),
            None => std::env::remove_var(self.key),
        }
    }
}

fn sample_ledger() -> QuotaLedger {
    let mut engines = BTreeMap::new();
    engines.insert(
        "groq-whisper".to_owned(),
        EngineQuota {
            engine_id: "groq-whisper".to_owned(),
            unit: "audio_seconds".to_owned(),
            bill_floor: GROQ_BILL_FLOOR_S,
            windows: vec![
                QuotaWindow {
                    window_id: WINDOW_DAY.to_owned(),
                    limit: 28_800,
                    used: 125,
                    reset_at: 1_700_086_400,
                },
                QuotaWindow {
                    window_id: WINDOW_REQUESTS.to_owned(),
                    limit: 2_000,
                    used: 7,
                    reset_at: 1_700_086_400,
                },
            ],
        },
    );
    engines.insert(
        "gemini-live".to_owned(),
        EngineQuota {
            engine_id: "gemini-live".to_owned(),
            unit: "audio_seconds".to_owned(),
            bill_floor: 0,
            windows: vec![
                QuotaWindow {
                    window_id: WINDOW_MINUTE.to_owned(),
                    limit: 15,
                    used: 3,
                    reset_at: 1_700_000_060,
                },
                QuotaWindow {
                    window_id: WINDOW_DAY.to_owned(),
                    limit: -1,
                    used: 45,
                    reset_at: 0,
                },
            ],
        },
    );
    engines.insert(
        "chat:openai".to_owned(),
        EngineQuota {
            engine_id: "chat:openai".to_owned(),
            unit: "requests".to_owned(),
            bill_floor: 0,
            windows: vec![
                QuotaWindow {
                    window_id: WINDOW_MINUTE.to_owned(),
                    limit: 60,
                    used: 12,
                    reset_at: 1_700_000_060,
                },
                QuotaWindow {
                    window_id: WINDOW_DAY.to_owned(),
                    limit: 500,
                    used: 99,
                    reset_at: 1_700_086_400,
                },
            ],
        },
    );
    QuotaLedger {
        version: SCHEMA_VERSION,
        engines,
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate sits under <root>/crates/<crate>")
        .to_path_buf()
}

fn run_python(repo: &Path, temp_root: &Path, script: &str, args: &[&str]) -> String {
    let mut spawn_errors = Vec::new();
    for interpreter in ["python", "python3"] {
        match Command::new(interpreter)
            .arg("-c")
            .arg(script)
            .args(args)
            .current_dir(repo)
            .env("LOCALAPPDATA", temp_root)
            .env("USERPROFILE", temp_root)
            .env("XDG_CONFIG_HOME", temp_root)
            .env("HOME", temp_root)
            .env("PYTHONIOENCODING", "utf-8")
            .output()
        {
            Ok(output) => {
                if interpreter == "python" && output.status.code() == Some(9009) {
                    spawn_errors.push(format!("{interpreter}: Windows Store stub 9009"));
                    continue;
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success(),
                    "{interpreter} failed (exit {:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr)
                );
                return stdout.trim().to_owned();
            }
            Err(error) => spawn_errors.push(format!("{interpreter}: {error}")),
        }
    }
    panic!(
        "python or python3 must be installed for schema v1 interop ({})",
        spawn_errors.join("; ")
    );
}

#[test]
fn missing_corrupt_non_object_and_invalid_utf8_degrade_to_empty_ledger_without_writing() {
    // 1. Missing directory and missing file create nothing.
    let sandbox = TempDir::new("missing-corrupt");
    let absent_dir = sandbox.path.join("never-created");
    let absent_store = QuotaStore::for_directory(&absent_dir);
    assert_eq!(absent_store.read_bytes(), Ok(None));
    assert_eq!(load_quota_ledger(&absent_store), empty_ledger());
    assert!(
        !absent_dir.exists(),
        "load_quota_ledger on a missing directory must never create it"
    );

    let dir = TempDir::new("degrade-existing-dir");
    let store = QuotaStore::for_directory(&dir.path);
    assert_eq!(load_quota_ledger(&store), empty_ledger());
    assert!(
        dir.entries().is_empty(),
        "reading missing quota_state.json must create no file"
    );

    // 2. Corrupt JSON, non-object JSON values, and invalid UTF-8 leave file untouched.
    let bad_inputs: [(&str, &[u8]); 7] = [
        ("corrupt_json", b"{not valid json"),
        ("truncated", b"{\"version\": 1, \"engines\": "),
        ("array", b"[1, 2, 3]"),
        ("string", b"\"not-an-object\""),
        ("number", b"42"),
        ("null", b"null"),
        ("invalid_utf8", &[0xff, 0xfe, 0x7b, 0x22]),
    ];

    for (label, raw) in bad_inputs {
        dir.write_raw(raw);
        let loaded = load_quota_ledger(&store);
        assert_eq!(
            loaded,
            empty_ledger(),
            "`{label}` must degrade cleanly to empty_ledger()"
        );
        assert_eq!(
            dir.read_raw(),
            raw,
            "`{label}` must leave quota_state.json byte-unchanged"
        );
        assert_eq!(
            dir.entries(),
            vec![QUOTA_FILE.to_owned()],
            "`{label}` must create no temp files"
        );
    }

    // 3. Partially corrupt engine rows drop ONLY the bad engine row without rewriting.
    let partial_corrupt = br#"{
    "version": 1,
    "engines": {
        "bad-window": {
            "engine_id": "bad-window",
            "unit": "requests",
            "bill_floor": 0,
            "windows": [
                {"window_id": "minute", "limit": 5, "used": 1, "reset_at": 0},
                {"window_id": "day", "limit": "oops", "used": 0, "reset_at": 0}
            ]
        },
        "chat:openai": {
            "engine_id": "chat:openai",
            "unit": "requests",
            "bill_floor": 0,
            "windows": [
                {"window_id": "minute", "limit": 10, "used": 2, "reset_at": 1700000060}
            ]
        }
    }
}"#;
    dir.write_raw(partial_corrupt);
    let partial = load_quota_ledger(&store);
    assert_eq!(partial.version, SCHEMA_VERSION);
    assert_eq!(partial.engines.len(), 1);
    assert!(partial.engines.contains_key("chat:openai"));
    assert!(!partial.engines.contains_key("bad-window"));
    assert_eq!(dir.read_raw(), partial_corrupt);
}

#[test]
fn save_and_reload_quota_ledger_replaces_atomically_with_zero_temp_files() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = TempDir::new("atomic-roundtrip");
    let store = QuotaStore::for_directory(&dir.path);

    let initial = sample_ledger();
    save_quota_ledger(&store, &initial).expect("initial save to temp dir succeeds");
    assert_eq!(
        dir.entries(),
        vec![QUOTA_FILE.to_owned()],
        "atomic save must leave zero `.quota_state.json.*` temp files"
    );

    let reloaded = load_quota_ledger(&store);
    assert_eq!(reloaded, initial);
    assert_eq!(reloaded.version, SCHEMA_VERSION);

    let groq = reloaded.engines.get("groq-whisper").expect("groq row");
    assert_eq!(groq.unit, "audio_seconds");
    assert_eq!(groq.bill_floor, 10);
    assert_eq!(groq.windows.len(), 2);
    assert_eq!(groq.windows[0].window_id, WINDOW_DAY);
    assert_eq!(groq.windows[0].limit, 28_800);
    assert_eq!(groq.windows[0].used, 125);
    assert_eq!(groq.windows[0].reset_at, 1_700_086_400);
    assert_eq!(groq.windows[1].window_id, WINDOW_REQUESTS);
    assert_eq!(groq.windows[1].limit, 2_000);
    assert_eq!(groq.windows[1].used, 7);
    assert_eq!(groq.windows[1].reset_at, 1_700_086_400);

    let gemini = reloaded.engines.get("gemini-live").expect("gemini row");
    assert_eq!(gemini.unit, "audio_seconds");
    assert_eq!(gemini.bill_floor, 0);
    assert_eq!(gemini.windows[1].limit, -1);

    let chat = reloaded.engines.get("chat:openai").expect("chat row");
    assert_eq!(chat.unit, "requests");
    assert_eq!(chat.bill_floor, 0);

    // Mutate and replace an existing `quota_state.json` atomically.
    let mut mutated = charge(&reloaded, "groq-whisper", 20, 1_700_000_000);
    mutated = record_vendor_usage(&mutated, "gemini-live", WINDOW_MINUTE, 8, 1_700_000_090);
    mutated = mark_exhausted(&mutated, "chat:openai", 1_700_000_300, 1_700_000_000);

    save_quota_ledger(&store, &mutated).expect("atomic overwrite succeeds");
    assert_eq!(
        dir.entries(),
        vec![QUOTA_FILE.to_owned()],
        "atomic replace must leave zero `.quota_state.json.*` temp files"
    );
    assert_eq!(load_quota_ledger(&store), mutated);

    // Empty ledger round-trips cleanly too.
    let empty = empty_ledger();
    save_quota_ledger(&store, &empty).expect("empty ledger save succeeds");
    assert_eq!(dir.entries(), vec![QUOTA_FILE.to_owned()]);
    assert_eq!(load_quota_ledger(&store), empty);
}

#[test]
fn quota_store_guard_rejects_production_directory_and_unavailable_env() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    // Read-only ambient path shape assertion (never touches real production dir).
    if let Some(ambient_quota) = production_quota_path() {
        assert_eq!(
            ambient_quota.file_name().and_then(|n| n.to_str()),
            Some(QUOTA_FILE)
        );
        assert_eq!(
            ambient_quota
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some(CONFIG_SUBDIR)
        );
    }

    let sandbox = TempDir::new("prod-guard");
    let redirect_appdata = sandbox.path.join("appdata");
    let redirect_home = sandbox.path.join("home");
    let _g1 = EnvGuard::redirect("LOCALAPPDATA", &redirect_appdata);
    let _g2 = EnvGuard::redirect("USERPROFILE", &redirect_home);
    let _g3 = EnvGuard::redirect("XDG_CONFIG_HOME", &redirect_appdata);
    let _g4 = EnvGuard::redirect("HOME", &redirect_home);

    let resolved = production_config_directory().expect("production dir resolves under redirect");
    assert_eq!(resolved, redirect_appdata.join(CONFIG_SUBDIR));
    assert!(!resolved.exists());

    let ledger = sample_ledger();
    let prod_store = QuotaStore::for_directory(&resolved);

    assert_eq!(
        prod_store.write_atomic(b"{\"version\": 1, \"engines\": {}}\n"),
        Err(StoreError::ProductionWriteForbidden)
    );
    assert_eq!(
        save_quota_ledger(&prod_store, &ledger),
        Err(SaveError::ProductionWriteForbidden)
    );

    // Trailing-separator and Windows case-folding bypass checks.
    let trailing_store = QuotaStore::for_directory(format!(
        "{}{}",
        resolved.display(),
        std::path::MAIN_SEPARATOR
    ));
    assert_eq!(
        save_quota_ledger(&trailing_store, &ledger),
        Err(SaveError::ProductionWriteForbidden)
    );
    #[cfg(windows)]
    {
        let upper_store = QuotaStore::for_directory(resolved.to_string_lossy().to_uppercase());
        assert_eq!(
            save_quota_ledger(&upper_store, &ledger),
            Err(SaveError::ProductionWriteForbidden)
        );
    }

    assert!(!resolved.exists(), "production dir must remain absent");
    assert!(
        !redirect_appdata.exists(),
        "no parent directory may be created on production refusal"
    );

    // Unset ALL config-root env vars -> `DirectoryUnavailable` fail-closed.
    {
        let _u1 = EnvGuard::remove("LOCALAPPDATA");
        let _u2 = EnvGuard::remove("USERPROFILE");
        let _u3 = EnvGuard::remove("XDG_CONFIG_HOME");
        let _u4 = EnvGuard::remove("HOME");

        assert_eq!(production_config_directory(), None);
        assert_eq!(production_quota_path(), None);

        let blocked_temp = sandbox.path.join("blocked-when-env-unset");
        let blocked_store = QuotaStore::for_directory(&blocked_temp);
        assert_eq!(
            blocked_store.write_atomic(b"{\"version\": 1, \"engines\": {}}\n"),
            Err(StoreError::DirectoryUnavailable),
            "store must fail closed with DirectoryUnavailable when env vars are unset"
        );
        assert_eq!(
            save_quota_ledger(&blocked_store, &ledger),
            Err(SaveError::ProductionWriteForbidden),
            "save_quota_ledger must fail closed when production directory is unavailable"
        );
        assert!(
            !blocked_temp.exists(),
            "DirectoryUnavailable refusal must create no directory or temp file"
        );
    }

    // Positive control after env vars are restored to redirected sandbox.
    let allowed_dir = sandbox.path.join("allowed");
    let allowed_store = QuotaStore::for_directory(&allowed_dir);
    save_quota_ledger(&allowed_store, &ledger)
        .expect("non-production temp dir must be writable once env resolves");
    assert!(allowed_dir.join(QUOTA_FILE).is_file());
}

#[test]
fn python_to_rust_to_python_quota_state_round_trips_schema_v1_losslessly() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    let dir = TempDir::new("py-rs-interop");
    let py_sandbox = TempDir::new("py-env-sandbox");
    let repo = repo_root();
    let quota_file_str = dir.quota_path().to_string_lossy().into_owned();

    // Step 1: Python `quota_ledger.py::to_state` writes `quota_state.json`.
    let py_write_script = r#"
import json, sys
import quota_ledger as ql

target = sys.argv[1]
overrides = {
    "groq-whisper.day": 28800,
    "groq-whisper.requests": 2000,
    "gemini-live.minute": 15,
    "chat:openai.minute": 60,
    "chat:openai.day": 500,
}
engines = {
    eid: ql.default_engine_quota(eid, overrides)
    for eid in ("groq-whisper", "gemini-live", "chat:openai")
}
ledger = ql.QuotaLedger(ql.SCHEMA_VERSION, engines)
ledger = ql.charge(ledger, "groq-whisper", 25, 1700000100)
ledger = ql.record_vendor_usage(ledger, "gemini-live", ql.WINDOW_MINUTE, 4, 1700000160)
ledger = ql.charge(ledger, "chat:openai", 1, 1700000100)

state = ql.to_state(ledger)
with open(target, "w", encoding="utf-8") as handle:
    json.dump(state, handle, indent=4, ensure_ascii=False)
    handle.write("\n")
print("ok")
"#;
    let out = run_python(&repo, &py_sandbox.path, py_write_script, &[&quota_file_str]);
    assert_eq!(out, "ok");

    // Step 2: Rust `QuotaStore` + `load_quota_ledger` reads Python's `quota_state.json`.
    let store = QuotaStore::for_directory(&dir.path);
    let loaded = load_quota_ledger(&store);
    assert_eq!(loaded.version, 1);
    assert_eq!(loaded.engines.len(), 3);

    let groq = loaded.engines.get("groq-whisper").expect("groq loaded");
    assert_eq!(groq.unit, "audio_seconds");
    assert_eq!(groq.bill_floor, 10);
    assert_eq!(groq.windows[0].used, 25);
    assert_eq!(groq.windows[1].used, 1);

    let gemini = loaded.engines.get("gemini-live").expect("gemini loaded");
    assert_eq!(gemini.windows[0].limit, 15);
    assert_eq!(gemini.windows[0].used, 4);
    assert_eq!(gemini.windows[0].reset_at, 1_700_000_160);
    assert_eq!(gemini.windows[1].limit, -1);

    // Step 3: Rust mutates and atomically saves `quota_state.json`.
    let billed = billable_units(12.3, GROQ_BILL_FLOOR_S);
    assert_eq!(billed, 13);
    let mut updated = charge(&loaded, "groq-whisper", billed, 1_700_000_120);
    updated = record_vendor_usage(&updated, "gemini-live", WINDOW_MINUTE, 9, 1_700_000_180);
    updated = mark_exhausted(&updated, "chat:openai", 1_700_000_240, 1_700_000_120);

    save_quota_ledger(&store, &updated).expect("rust save succeeds");
    assert_eq!(dir.entries(), vec![QUOTA_FILE.to_owned()]);

    // Capture Rust's verdicts to compare with Python after `from_state`.
    let rs_groq_rem = remaining(&updated, "groq-whisper", 1_700_000_120);
    let rs_gemini_rem = remaining(&updated, "gemini-live", 1_700_000_120);
    let rs_chat_admit = check_admission(&updated, "chat:openai", 1, 1_700_000_120);
    let rs_chat_paused = engine_paused(&updated, "chat:openai", 1_700_000_120);
    assert!(!rs_chat_admit.ok);
    assert!(rs_chat_paused);

    // Step 4: Python reads Rust's `quota_state.json` through `ql.from_state`.
    let py_read_script = r#"
import json, sys
import quota_ledger as ql

target = sys.argv[1]
with open(target, "r", encoding="utf-8") as handle:
    raw = json.load(handle)

restored = ql.from_state(raw)
assert restored.version == ql.SCHEMA_VERSION, f"version mismatch: {restored.version}"
assert ql.to_state(restored) == raw, "to_state(from_state(raw)) must match Rust JSON losslessly"

now = 1700000120
chat_adm = ql.check_admission(restored, "chat:openai", 1, now)
print(json.dumps({
    "groq_day_used": restored.engines["groq-whisper"].windows[0].used,
    "groq_req_used": restored.engines["groq-whisper"].windows[1].used,
    "gemini_min_used": restored.engines["gemini-live"].windows[0].used,
    "gemini_min_reset": restored.engines["gemini-live"].windows[0].reset_at,
    "gemini_day_limit": restored.engines["gemini-live"].windows[1].limit,
    "chat_min_used": restored.engines["chat:openai"].windows[0].used,
    "chat_day_used": restored.engines["chat:openai"].windows[1].used,
    "groq_rem": ql.remaining(restored, "groq-whisper", now),
    "gemini_rem": ql.remaining(restored, "gemini-live", now),
    "chat_ok": chat_adm.ok,
    "chat_paused": ql.engine_paused(restored, "chat:openai", now),
}))
"#;
    let summary_json = run_python(&repo, &py_sandbox.path, py_read_script, &[&quota_file_str]);
    let summary = match ConfigDocument::parse_json(&summary_json).expect("valid JSON summary") {
        ParsedConfig::Object(doc) => doc,
        ParsedConfig::NonObject => panic!("expected object"),
    };
    assert_eq!(
        summary.get("groq_day_used").and_then(Value::as_i64),
        Some(38)
    );
    assert_eq!(
        summary.get("groq_req_used").and_then(Value::as_i64),
        Some(2)
    );
    assert_eq!(
        summary.get("gemini_min_used").and_then(Value::as_i64),
        Some(9)
    );
    assert_eq!(
        summary.get("gemini_min_reset").and_then(Value::as_i64),
        Some(1_700_000_180)
    );
    assert_eq!(
        summary.get("gemini_day_limit").and_then(Value::as_i64),
        Some(-1)
    );
    assert_eq!(
        summary.get("chat_min_used").and_then(Value::as_i64),
        Some(60)
    );
    assert_eq!(
        summary.get("chat_day_used").and_then(Value::as_i64),
        Some(500)
    );
    assert_eq!(
        summary.get("groq_rem").and_then(Value::as_i64),
        Some(rs_groq_rem)
    );
    assert_eq!(
        summary.get("gemini_rem").and_then(Value::as_i64),
        Some(rs_gemini_rem)
    );
    assert_eq!(
        summary.get("chat_ok").and_then(Value::as_bool),
        Some(rs_chat_admit.ok)
    );
    assert_eq!(
        summary.get("chat_paused").and_then(Value::as_bool),
        Some(rs_chat_paused)
    );
}

#[test]
fn quota_state_json_is_d11_clean_with_counters_ids_and_timestamps_only() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = TempDir::new("d11-clean");
    let store = QuotaStore::for_directory(&dir.path);

    let ledger = sample_ledger();
    save_quota_ledger(&store, &ledger).expect("save to temp dir succeeds");

    let raw_bytes = dir.read_raw();
    let raw_text = std::str::from_utf8(&raw_bytes).expect("quota_state.json must be UTF-8");
    assert!(
        raw_text.ends_with('\n'),
        "quota_state.json must end with trailing newline"
    );

    // D11 secret/transcript vocabulary must never appear anywhere on disk.
    for forbidden in [
        "api_key",
        "dpapi:",
        "base64:",
        "sk-",
        "AIza",
        "transcript",
        "secret",
        "paused",
    ] {
        assert!(
            !raw_text.contains(forbidden),
            "D11 violation: quota_state.json contained forbidden token `{forbidden}`"
        );
    }

    let doc = match ConfigDocument::parse_json(raw_text).expect("valid JSON") {
        ParsedConfig::Object(doc) => doc,
        ParsedConfig::NonObject => panic!("expected top-level JSON object"),
    };

    let root_keys: BTreeSet<&str> = doc.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(root_keys, BTreeSet::from(["engines", "version"]));
    assert_eq!(doc.get("version").and_then(Value::as_i64), Some(1));

    let engines = doc
        .get("engines")
        .and_then(Value::as_object)
        .expect("engines object");
    let allowed_engine_keys = BTreeSet::from(["bill_floor", "engine_id", "unit", "windows"]);
    let allowed_window_keys = BTreeSet::from(["limit", "reset_at", "used", "window_id"]);
    let allowed_units = BTreeSet::from(["audio_seconds", "messages", "requests", "tokens"]);
    let allowed_windows = BTreeSet::from([WINDOW_DAY, WINDOW_MINUTE, WINDOW_REQUESTS]);

    for (map_key, row) in engines {
        let row_obj = row.as_object().expect("engine row must be object");
        let row_keys: BTreeSet<&str> = row_obj.keys().map(String::as_str).collect();
        assert_eq!(row_keys, allowed_engine_keys);
        assert_eq!(
            row_obj.get("engine_id").and_then(Value::as_str),
            Some(map_key.as_str())
        );
        let unit = row_obj
            .get("unit")
            .and_then(Value::as_str)
            .expect("unit string");
        assert!(allowed_units.contains(unit), "unexpected unit `{unit}`");
        let bill_floor = row_obj
            .get("bill_floor")
            .and_then(Value::as_i64)
            .expect("bill_floor integer");
        assert!(bill_floor >= 0);

        let windows = row_obj
            .get("windows")
            .and_then(Value::as_array)
            .expect("windows array");
        for win in windows {
            let win_obj = win.as_object().expect("window row must be object");
            let win_keys: BTreeSet<&str> = win_obj.keys().map(String::as_str).collect();
            assert_eq!(win_keys, allowed_window_keys);
            let window_id = win_obj
                .get("window_id")
                .and_then(Value::as_str)
                .expect("window_id string");
            assert!(
                allowed_windows.contains(window_id),
                "unexpected window_id `{window_id}`"
            );
            assert!(win_obj.get("limit").and_then(Value::as_i64).is_some());
            assert!(win_obj
                .get("used")
                .and_then(Value::as_i64)
                .is_some_and(|v| v >= 0));
            assert!(win_obj
                .get("reset_at")
                .and_then(Value::as_i64)
                .is_some_and(|v| v >= 0));
        }
    }
}
