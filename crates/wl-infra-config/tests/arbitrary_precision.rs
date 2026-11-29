//! Phase 25 — `arbitrary_precision` round-trip & M23 coercion gate (temp dirs only).
//!
//! QA-owned, test-only file: edits no production code, no manifest, and
//! writes only to unique directories under `std::env::temp_dir()`.
//!
//! Proves:
//! * `fixtures/weird-numbers.json` round-trips through `LoadConfig` + `SaveConfig`
//!   with BYTE-IDENTICAL numeric literals (`9223372036854775807`,
//!   `99999999999999999999`, `1.0`, `-0.0`) and Python-matching `1e+16`
//!   canonicalization (`serde_json` 1.0.149 `arbitrary_precision` positive-exponent
//!   sign normalization, idempotent on second save) and preserved unknown-key order;
//! * M23 `quota_limits` under `arbitrary_precision` rejects `1.0`, `1e16`,
//!   `99999999999999999999`, `true`, `0`, and `-5` in `normalize_dictation_keys`,
//!   while positive `i64` literals (`42`) survive cleanly.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::{
    DiscardNotices, LoadConfig, LoadOutcome, LoadedConfig, ProtectError, SaveConfig,
    SecretProtectorPort, UnprotectError,
};
use wl_domain::config::managed::{is_managed, normalize_dictation_keys, MANAGED_KEYS};
use wl_domain::quota::{default_engine_quota, from_state};
use wl_domain::{ConfigDocument, Map, ParsedConfig, SecretEnvelope, SecretString, Value};
use wl_infra_config::ConfigStore;

const FIXTURE_WEIRD_NUMBERS: &str = include_str!("fixtures/weird-numbers.json");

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
            "wl-qa-arbprec-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }

    fn write_config(&self, contents: &str) {
        fs::write(self.path.join("config.json"), contents.as_bytes()).expect("fixture written");
    }

    fn read_config_bytes(&self) -> Vec<u8> {
        fs::read(self.path.join("config.json")).expect("config.json must exist")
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

struct MockProtector;

impl SecretProtectorPort for MockProtector {
    fn protect(&self, plaintext: &SecretString) -> Result<SecretEnvelope, ProtectError> {
        Ok(SecretEnvelope::new(format!(
            "mock:{}",
            plaintext.expose().len()
        )))
    }

    fn unprotect(&self, envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
        if envelope.raw().starts_with("mock:") {
            Ok(SecretString::new("decoded"))
        } else {
            Err(UnprotectError::UnsupportedEnvelope)
        }
    }
}

fn load_from(dir: &TempDir) -> LoadedConfig {
    let store = ConfigStore::for_directory(&dir.path);
    LoadConfig::new(&store, &MockProtector, &DiscardNotices).run()
}

fn save_to(dir: &TempDir, loaded: &LoadedConfig) {
    let store = ConfigStore::for_directory(&dir.path);
    SaveConfig::new(&store, &MockProtector)
        .run(loaded)
        .expect("save to non-production temp dir must succeed");
}

fn parse_object(bytes: &[u8]) -> ConfigDocument {
    let text = std::str::from_utf8(bytes).expect("config.json must be valid UTF-8");
    match ConfigDocument::parse_json(text).expect("config.json must parse as JSON") {
        ParsedConfig::Object(doc) => doc,
        ParsedConfig::NonObject => panic!("expected top-level JSON object"),
    }
}

/// Extract the exact raw literal substring emitted on disk for a top-level
/// `"    \"<key>\": <token>"` line in `config.json` (LF-normalized).
fn disk_top_level_literal<'a>(saved_lf: &'a str, key: &str) -> &'a str {
    let prefix = format!("    \"{key}\": ");
    for line in saved_lf.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            return rest.strip_suffix(',').unwrap_or(rest);
        }
    }
    panic!("top-level key `{key}` not found in saved config.json:\n{saved_lf}");
}

#[test]
fn weird_numbers_fixture_preserves_byte_identical_literals_and_unknown_keys() {
    let dir = TempDir::new("weird-numbers-fidelity");
    dir.write_config(FIXTURE_WEIRD_NUMBERS);

    let loaded = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    save_to(&dir, &loaded);

    assert_eq!(
        dir.entries(),
        vec!["config.json".to_owned()],
        "atomic save must leave zero leftover temp files"
    );

    let first_bytes = dir.read_config_bytes();
    let first_text = std::str::from_utf8(&first_bytes).expect("saved config must be UTF-8");
    let normalized = first_text.replace("\r\n", "\n");

    let expected_literals = [
        ("unknown_int_max", "9223372036854775807"),
        ("unknown_big", "99999999999999999999"),
        // Option A ratified parity: `serde_json` 1.0.149 `arbitrary_precision`
        // normalizes unsigned positive exponents (`1e16` -> `1e+16`), matching
        // Python `config_manager.py` (`json.load`/`json.dump`) byte-for-byte.
        ("unknown_exp", "1e+16"),
        ("unknown_float", "1.0"),
        ("unknown_neg", "-0.0"),
    ];

    for (key, expected_literal) in expected_literals {
        assert_eq!(
            disk_top_level_literal(&normalized, key),
            expected_literal,
            "raw disk bytes for `{key}` must be byte-identical to `{expected_literal}`"
        );
    }

    let reparsed = parse_object(&first_bytes);
    for (key, expected_literal) in expected_literals {
        let value = reparsed
            .get(key)
            .unwrap_or_else(|| panic!("unknown key `{key}` missing after save"));
        match value {
            Value::Number(number) => assert_eq!(
                number.to_string(),
                expected_literal,
                "reparsed number token for `{key}` must remain `{expected_literal}`"
            ),
            other => panic!("expected Value::Number for `{key}`, got {other:?}"),
        }
    }

    // Verify unknown keys survive in exact first-seen order after managed keys.
    let expected_managed_count = MANAGED_KEYS.iter().filter(|k| **k != "api_key").count();
    let unknown_keys_in_output: Vec<&str> = reparsed
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| !is_managed(k) && *k != "api_key_protected")
        .collect();
    assert_eq!(
        unknown_keys_in_output,
        vec![
            "unknown_int_max",
            "unknown_big",
            "unknown_exp",
            "unknown_float",
            "unknown_neg",
        ],
        "unknown keys must retain exact insertion order"
    );
    let total_keys = reparsed.iter().count();
    assert_eq!(
        total_keys,
        expected_managed_count + expected_literals.len() + 1,
        "output must hold managed keys + unknown keys + api_key_protected"
    );

    // Second load -> save cycle must stay byte-identical (including `1e+16`).
    let reloaded = load_from(&dir);
    assert_eq!(reloaded.outcome, LoadOutcome::Canonical);
    save_to(&dir, &reloaded);
    let second_bytes = dir.read_config_bytes();
    assert_eq!(
        second_bytes, first_bytes,
        "load -> save -> load -> save must be byte-stable for weird-numbers.json"
    );
    let second_normalized = std::str::from_utf8(&second_bytes)
        .expect("second save UTF-8")
        .replace("\r\n", "\n");
    assert_eq!(
        disk_top_level_literal(&second_normalized, "unknown_exp"),
        "1e+16",
        "second-pass Rust save must preserve `1e+16` byte-identically"
    );
}

#[test]
fn nested_unknown_weird_numbers_and_second_save_stability() {
    let dir = TempDir::new("nested-weird-numbers");
    let raw_input = concat!(
        "{\n",
        "    \"provider\": \"openai\",\n",
        "    \"unknown_nested\": {\n",
        "        \"i64_min\": -9223372036854775808,\n",
        "        \"u64_max\": 18446744073709551615,\n",
        "        \"huge\": 123456789012345678901234567890,\n",
        "        \"trailing_zero\": 3.1400,\n",
        "        \"sci_plus\": 1e+16,\n",
        "        \"sci_neg\": 1e-9,\n",
        "        \"neg_zero\": -0.0,\n",
        "        \"arr\": [99999999999999999999, 1e+16, 1.0, -0.0, 9223372036854775807]\n",
        "    }\n",
        "}\n"
    );
    dir.write_config(raw_input);

    let loaded = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    save_to(&dir, &loaded);

    let saved_bytes = dir.read_config_bytes();
    let saved_lf = std::str::from_utf8(&saved_bytes)
        .expect("saved config UTF-8")
        .replace("\r\n", "\n");

    for expected_fragment in [
        "\"i64_min\": -9223372036854775808,",
        "\"u64_max\": 18446744073709551615,",
        "\"huge\": 123456789012345678901234567890,",
        "\"trailing_zero\": 3.1400,",
        "\"sci_plus\": 1e+16,",
        "\"sci_neg\": 1e-9,",
        "\"neg_zero\": -0.0,",
        "99999999999999999999,",
        "1e+16,",
        "1.0,",
        "-0.0,",
        "9223372036854775807",
    ] {
        assert!(
            saved_lf.contains(expected_fragment),
            "expected nested literal fragment `{expected_fragment}` in saved config:\n{saved_lf}"
        );
    }

    // Subsequent load -> save cycle on already-canonical output stays byte-identical.
    let reloaded = load_from(&dir);
    save_to(&dir, &reloaded);
    assert_eq!(dir.read_config_bytes(), saved_bytes);
}

#[test]
fn m23_quota_limits_under_arbitrary_precision_rejects_non_positive_i64_and_keeps_42() {
    let raw_json = r#"{
        "quota_limits": {
            "float_literal": 1.0,
            "exp_literal": 1e16,
            "above_i64_max": 99999999999999999999,
            "i64_max_plus_one": 9223372036854775808,
            "bool_true": true,
            "zero": 0,
            "negative": -5,
            "string_val": "42",
            "valid": 42
        },
        "unknown_big": 99999999999999999999,
        "unknown_float": 1.0,
        "unknown_neg": -0.0
    }"#;

    let doc = match ConfigDocument::parse_json(raw_json).expect("valid JSON") {
        ParsedConfig::Object(doc) => doc,
        ParsedConfig::NonObject => panic!("expected object"),
    };

    // 1. Direct `normalize_dictation_keys` check on parsed arbitrary_precision Values.
    let mut view: Map<String, Value> = doc.raw().clone();
    normalize_dictation_keys(&mut view);

    let limits = view
        .get("quota_limits")
        .and_then(Value::as_object)
        .expect("quota_limits must normalize to an object");
    assert_eq!(
        limits.len(),
        1,
        "only positive i64 literals may survive M23 under arbitrary_precision; got {limits:?}"
    );
    assert_eq!(limits.get("valid").and_then(Value::as_i64), Some(42));
    for rejected_key in [
        "float_literal",
        "exp_literal",
        "above_i64_max",
        "i64_max_plus_one",
        "bool_true",
        "zero",
        "negative",
        "string_val",
    ] {
        assert!(
            !limits.contains_key(rejected_key),
            "M23 must reject `{rejected_key}` under arbitrary_precision"
        );
    }

    // Exact i64::MAX boundary still passes as positive i64.
    let max_doc =
        match ConfigDocument::parse_json(r#"{"quota_limits": {"max_ok": 9223372036854775807}}"#)
            .expect("valid JSON")
        {
            ParsedConfig::Object(doc) => doc,
            ParsedConfig::NonObject => panic!("expected object"),
        };
    let mut max_view = max_doc.raw().clone();
    normalize_dictation_keys(&mut max_view);
    let max_limits = max_view
        .get("quota_limits")
        .and_then(Value::as_object)
        .expect("quota_limits map");
    assert_eq!(
        max_limits.get("max_ok").and_then(Value::as_i64),
        Some(i64::MAX)
    );

    // 2. LoadConfig + SaveConfig preserves unknown weird numbers byte-identically
    //    while emitting M23-normalized `quota_limits` (`42` only).
    let dir = TempDir::new("m23-arbitrary-precision");
    dir.write_config(raw_json);
    let loaded = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    let view_limits = loaded
        .view
        .get("quota_limits")
        .and_then(Value::as_object)
        .expect("view quota_limits");
    assert_eq!(view_limits.len(), 1);
    assert_eq!(view_limits.get("valid").and_then(Value::as_i64), Some(42));
    assert_eq!(
        loaded
            .document
            .get("quota_limits")
            .and_then(Value::as_object)
            .map(Map::len),
        Some(9),
        "raw document keeps unnormalized input verbatim"
    );

    save_to(&dir, &loaded);
    let saved_bytes = dir.read_config_bytes();
    let saved_lf = std::str::from_utf8(&saved_bytes)
        .expect("saved UTF-8")
        .replace("\r\n", "\n");
    assert_eq!(
        disk_top_level_literal(&saved_lf, "unknown_big"),
        "99999999999999999999"
    );
    assert_eq!(disk_top_level_literal(&saved_lf, "unknown_float"), "1.0");
    assert_eq!(disk_top_level_literal(&saved_lf, "unknown_neg"), "-0.0");

    let reparsed = parse_object(&saved_bytes);
    let saved_limits = reparsed
        .get("quota_limits")
        .and_then(Value::as_object)
        .expect("saved quota_limits");
    assert_eq!(saved_limits.len(), 1);
    assert_eq!(saved_limits.get("valid").and_then(Value::as_i64), Some(42));
}

#[test]
fn quota_domain_override_and_from_state_reject_arbitrary_precision_non_i64_literals() {
    let overrides_doc = match ConfigDocument::parse_json(
        r#"{
            "groq-whisper.day": 1.0,
            "groq-whisper.requests": 1e16,
            "gemini-live.minute": 99999999999999999999,
            "gemini-live.day": true,
            "chat:openai.minute": 0,
            "chat:openai.day": -5,
            "chat:groq.minute": 42
        }"#,
    )
    .expect("valid JSON")
    {
        ParsedConfig::Object(doc) => doc,
        ParsedConfig::NonObject => panic!("expected object"),
    };

    let groq = default_engine_quota("groq-whisper", overrides_doc.raw());
    assert!(groq.windows.iter().all(|w| w.limit == -1));

    let gemini = default_engine_quota("gemini-live", overrides_doc.raw());
    assert!(gemini.windows.iter().all(|w| w.limit == -1));

    let openai = default_engine_quota("chat:openai", overrides_doc.raw());
    assert!(openai.windows.iter().all(|w| w.limit == -1));

    let groq_chat = default_engine_quota("chat:groq", overrides_doc.raw());
    assert_eq!(groq_chat.windows[0].window_id, "minute");
    assert_eq!(groq_chat.windows[0].limit, 42);
    assert_eq!(groq_chat.windows[1].window_id, "day");
    assert_eq!(groq_chat.windows[1].limit, -1);

    // Persisted quota_state JSON with `1.0` / `1e16` / `>i64::MAX` drops the bad engine row cleanly.
    let corrupt_state = match ConfigDocument::parse_json(
        r#"{
            "version": 1,
            "engines": {
                "bad-float": {
                    "engine_id": "bad-float",
                    "unit": "requests",
                    "bill_floor": 0,
                    "windows": [{"window_id": "minute", "limit": 1.0, "used": 0, "reset_at": 0}]
                },
                "bad-exp": {
                    "engine_id": "bad-exp",
                    "unit": "requests",
                    "bill_floor": 0,
                    "windows": [{"window_id": "minute", "limit": 1e16, "used": 0, "reset_at": 0}]
                },
                "bad-big": {
                    "engine_id": "bad-big",
                    "unit": "requests",
                    "bill_floor": 0,
                    "windows": [{"window_id": "minute", "limit": 99999999999999999999, "used": 0, "reset_at": 0}]
                },
                "chat:groq": {
                    "engine_id": "chat:groq",
                    "unit": "requests",
                    "bill_floor": 0,
                    "windows": [{"window_id": "minute", "limit": 42, "used": 3, "reset_at": 1700000060}]
                }
            }
        }"#,
    )
    .expect("valid JSON")
    {
        ParsedConfig::Object(doc) => doc,
        ParsedConfig::NonObject => panic!("expected object"),
    };

    let restored = from_state(&Value::Object(corrupt_state.raw().clone()));
    assert_eq!(restored.engines.len(), 1);
    let kept = restored.engines.get("chat:groq").expect("valid row kept");
    assert_eq!(kept.windows[0].limit, 42);
    assert_eq!(kept.windows[0].used, 3);
    assert_eq!(kept.windows[0].reset_at, 1_700_000_060);
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate sits under <root>/crates/<crate>")
        .to_path_buf()
}

fn run_python_in_temp_root(repo: &Path, temp_root: &Path, script: &str) -> String {
    let mut spawn_errors = Vec::new();
    for interpreter in ["python", "python3"] {
        match Command::new(interpreter)
            .arg("-c")
            .arg(script)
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
                    "{interpreter} failed (exit {:?})\nstdout:\n{stdout}\nstderr:\n{}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr)
                );
                return stdout.trim().to_owned();
            }
            Err(error) => spawn_errors.push(format!("{interpreter}: {error}")),
        }
    }
    panic!(
        "python or python3 required for Python parity check ({})",
        spawn_errors.join("; ")
    );
}

#[test]
fn weird_numbers_matches_python_config_manager_json_literals() {
    let rust_dir = TempDir::new("weird-rust-parity");
    rust_dir.write_config(FIXTURE_WEIRD_NUMBERS);
    let loaded = load_from(&rust_dir);
    save_to(&rust_dir, &loaded);
    let rust_bytes = rust_dir.read_config_bytes();
    let rust_lf = std::str::from_utf8(&rust_bytes)
        .expect("rust config UTF-8")
        .replace("\r\n", "\n");

    let py_sandbox = TempDir::new("weird-py-parity");
    let py_config_dir = py_sandbox.path.join("WhisperLive");
    fs::create_dir_all(&py_config_dir).expect("temp WhisperLive dir");
    fs::write(
        py_config_dir.join("config.json"),
        FIXTURE_WEIRD_NUMBERS.as_bytes(),
    )
    .expect("python input fixture written");

    let repo = repo_root();
    let script = r#"
import config_manager as cm
cfg = cm.load_config()
assert cm.save_config(cfg), "python save_config failed"
print(str(cm.get_config_path()))
"#;
    let py_path_str = run_python_in_temp_root(&repo, &py_sandbox.path, script);
    let expected_py_path = py_config_dir.join("config.json");
    assert_eq!(
        PathBuf::from(&py_path_str),
        expected_py_path,
        "Python must only ever write inside temp sandbox"
    );

    let py_bytes = fs::read(&expected_py_path).expect("python saved config");
    let py_lf = std::str::from_utf8(&py_bytes)
        .expect("python config UTF-8")
        .replace("\r\n", "\n");

    for key in [
        "unknown_int_max",
        "unknown_big",
        "unknown_exp",
        "unknown_float",
        "unknown_neg",
    ] {
        assert_eq!(
            disk_top_level_literal(&rust_lf, key),
            disk_top_level_literal(&py_lf, key),
            "Rust and Python config_manager must emit identical literal for `{key}`"
        );
    }
}
