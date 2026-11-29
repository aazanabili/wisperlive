//! Phase 3 contract tests — A3 §11 fixtures on TEMP directories only.
//!
//! QA-owned (plan rust-rewrite-phase1, Phase 3). Every test here runs against
//! a unique directory under the OS temp dir; nothing in this file can reach
//! the production config path (that refusal is proven in
//! `save_production_guard.rs`).
//!
//! Covered contracts:
//! * fixture 1  minimal.json        → defaults-only typed view
//! * fixture 2  unknown-keys.json   → unknown keys byte-preserved, M1–M12 provider
//!   normalization on write (unknown id → custom,
//!   managed strays cleared), A3 §5.4 disk ordering,
//!   idempotent double save
//! * fixture 3  envelopes-preserved → D-1 byte-identical envelopes incl. an
//!   undecryptable `dpapi:` slot, payload-free notices
//! * fixture 4  legacy-plaintext    → K8 rewrite is a FLAG, file untouched
//! * fixture 5  bad-types.json      → M13–M23 + K1 coercion exactly, document raw
//! * fixture 6  malformed/not-an-object/invalid-UTF-8 → defaults, file byte-unchanged
//! * fixture 7  weird-numbers.json  → load+save without crash (byte fidelity is
//!   the WRITE-PATH-ON-PROD gate, C-1/R-2)
//! * atomic writer never leaves partial or temp files behind

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::{
    ConfigStorePort, DomainEvent, LoadConfig, LoadOutcome, LoadedConfig, NoticePort, ProtectError,
    SaveConfig, SaveError, SecretProtectorPort, UnprotectError,
};
use wl_domain::config::managed::MANAGED_KEYS;
use wl_domain::config::managed::{default_config, is_managed, normalize_dictation_keys};
use wl_domain::{ConfigDocument, ParsedConfig, SecretEnvelope, SecretString, Value};
use wl_infra_config::ConfigStore;

const FIXTURE_MINIMAL: &str = include_str!("fixtures/minimal.json");
const FIXTURE_UNKNOWN_KEYS: &str = include_str!("fixtures/unknown-keys.json");
const FIXTURE_ENVELOPES: &str = include_str!("fixtures/envelopes-preserved.json");
const FIXTURE_LEGACY_PLAINTEXT: &str = include_str!("fixtures/legacy-plaintext.json");
const FIXTURE_BAD_TYPES: &str = include_str!("fixtures/bad-types.json");
const FIXTURE_MALFORMED: &str = include_str!("fixtures/malformed.json");
const FIXTURE_NOT_AN_OBJECT: &str = include_str!("fixtures/not-an-object.json");
const FIXTURE_WEIRD_NUMBERS: &str = include_str!("fixtures/weird-numbers.json");

// ---------------------------------------------------------------------------
// Isolated temp-dir harness (no third-party crates allowed: binding item 2)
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
            "wl-qa-config-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }

    fn write_config(&self, contents: &str) -> Vec<u8> {
        let bytes = contents.as_bytes().to_vec();
        fs::write(self.path.join("config.json"), &bytes).expect("fixture written");
        bytes
    }

    fn read_config(&self) -> Vec<u8> {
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

/// Deterministic reversible mock behind the protector seam (A3 §7.3
/// `FailingMock`/`Base64Protector` role): envelopes are `mock:<hex>`.
struct MockProtector;

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let digits = text.as_bytes();
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in digits.chunks(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        out.push(((high << 4) | low) as u8);
    }
    Some(out)
}

impl SecretProtectorPort for MockProtector {
    fn protect(&self, plaintext: &SecretString) -> Result<SecretEnvelope, ProtectError> {
        Ok(SecretEnvelope::new(format!(
            "mock:{}",
            hex_encode(plaintext.expose().as_bytes())
        )))
    }

    fn unprotect(&self, envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
        let raw = envelope.raw();
        if let Some(payload) = raw.strip_prefix("mock:") {
            let bytes = hex_decode(payload).ok_or(UnprotectError::InvalidEncoding)?;
            return String::from_utf8(bytes)
                .map(SecretString::new)
                .map_err(|_| UnprotectError::DecryptFailed);
        }
        // Recognized envelope formats the mock cannot decrypt are a DECRYPT
        // failure (A3 §7.1 taxonomy); only unknown prefixes are unsupported.
        if raw.starts_with("dpapi:") || raw.starts_with("base64:") {
            return Err(UnprotectError::DecryptFailed);
        }
        Err(UnprotectError::UnsupportedEnvelope)
    }
}

/// Captures the redacted `Debug` rendering of every notice — the exact text a
/// sink like `wl-config-tool`'s stderr would print.
#[derive(Default)]
struct RecordingNotices(Mutex<Vec<String>>);

impl RecordingNotices {
    fn lines(&self) -> Vec<String> {
        self.0.lock().expect("notice lock").clone()
    }
}

impl NoticePort for RecordingNotices {
    fn notify(&self, event: &DomainEvent) {
        self.0
            .lock()
            .expect("notice lock")
            .push(format!("{event:?}"));
    }
}

fn load_from(dir: &TempDir) -> (LoadedConfig, Vec<String>) {
    let store = ConfigStore::for_directory(&dir.path);
    let protector = MockProtector;
    let notices = RecordingNotices::default();
    let loaded = LoadConfig::new(&store, &protector, &notices).run();
    (loaded, notices.lines())
}

fn save_to(dir: &TempDir, loaded: &LoadedConfig) -> Result<(), SaveError> {
    let store = ConfigStore::for_directory(&dir.path);
    let protector = MockProtector;
    SaveConfig::new(&store, &protector).run(loaded)
}

fn parse_object(bytes: &[u8]) -> ConfigDocument {
    let text = std::str::from_utf8(bytes).expect("config must be UTF-8");
    match ConfigDocument::parse_json(text).expect("config must parse") {
        ParsedConfig::Object(document) => document,
        ParsedConfig::NonObject => panic!("expected a top-level object"),
    }
}

const PROVIDER_KEYS: [&str; 5] = [
    "provider",
    "provider_variant",
    "provider_base_url",
    "model",
    "transcription_model",
];

// ---------------------------------------------------------------------------
// Fixture 1 — defaults only
// ---------------------------------------------------------------------------

#[test]
fn fixture_minimal_yields_the_exact_default_view() {
    let dir = TempDir::new("minimal");
    dir.write_config(FIXTURE_MINIMAL);
    let (loaded, notices) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    assert_eq!(
        loaded.view,
        default_config(),
        "a defaults-only file must normalize to DEFAULT_CONFIG exactly"
    );
    assert!(!loaded.needs_rewrite);
    assert!(
        notices.is_empty(),
        "clean load must surface no notices: {notices:?}"
    );
    assert_eq!(loaded.base64_fallback_count, 0);
}

// ---------------------------------------------------------------------------
// Fixture 2 — unknown keys round-trip on a temp dir
// ---------------------------------------------------------------------------

#[test]
fn fixture_unknown_keys_and_envelopes_round_trip_on_temp_dir() {
    let dir = TempDir::new("unknown-keys");
    dir.write_config(FIXTURE_UNKNOWN_KEYS);
    let original = parse_object(&dir.read_config());

    let (loaded, _) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    save_to(&dir, &loaded).expect("save to a temp dir must succeed");

    let first_save = dir.read_config();
    let output = parse_object(&first_save);

    // Unknown keys: every value byte-identical after load → save.
    let unknown_keys: Vec<String> = original
        .iter()
        .map(|(key, _)| key.clone())
        .filter(|key| !is_managed(key) && key != "api_key_protected")
        .collect();
    assert!(
        unknown_keys.iter().any(|key| key == "unknown_top"),
        "fixture must contain unknown keys"
    );
    for key in &unknown_keys {
        assert_eq!(
            output.get(key),
            original.get(key),
            "unknown key `{key}` must round-trip byte-identically"
        );
    }

    // M1–M12 normalization is ACTIVE on the write path: the load view is
    // normalized (`providers::normalize_config`) and the save emits managed
    // keys from the view. `providers.py::normalize_config` maps the unknown
    // id to `custom`, clears the two managed strays (variant,
    // transcription_model) and — M4 IFF — leaves URL and model byte-identical.
    assert_eq!(
        original.get("provider"),
        Some(&Value::String("totally-unknown-provider-xyz".to_owned())),
        "fixture must start with an unknown provider id"
    );
    let expected_provider_keys: [(&str, Value); 5] = [
        ("provider", Value::String("custom".to_owned())),
        ("provider_variant", Value::String(String::new())),
        (
            "provider_base_url",
            Value::String("http://example.invalid/custom".to_owned()),
        ),
        ("model", Value::String("  model with spaces  ".to_owned())),
        ("transcription_model", Value::String(String::new())),
    ];
    let mut pinned: Vec<&str> = expected_provider_keys.iter().map(|(key, _)| *key).collect();
    pinned.sort_unstable();
    let mut contract: Vec<&str> = PROVIDER_KEYS.to_vec();
    contract.sort_unstable();
    assert_eq!(
        pinned, contract,
        "the pinned expectations must cover exactly the five managed provider keys"
    );
    for (key, expected) in &expected_provider_keys {
        assert_eq!(
            output.get(key),
            Some(expected),
            "provider key `{key}` must be written back NORMALIZED (M1–M12 active, providers.py parity)"
        );
    }
    // §4.5 verbatim scalar with a type Python would not coerce (D-5: the
    // consumer fails closed but the file keeps it verbatim).
    assert_eq!(
        output.get("minimize_to_tray"),
        Some(&Value::String("yes".to_owned()))
    );

    // A3 §5.4 disk ordering: managed keys (minus `api_key`) in DEFAULT order,
    // unknown keys in first-seen order, `api_key_protected` appended LAST.
    let mut expected: Vec<String> = MANAGED_KEYS
        .iter()
        .filter(|key| **key != "api_key")
        .map(|key| (*key).to_owned())
        .collect();
    for key in &unknown_keys {
        expected.push(key.clone());
    }
    expected.push("api_key_protected".to_owned());
    let actual: Vec<String> = output.iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(actual, expected, "A3 §5.4 disk key order must hold");

    // The plaintext `api_key` must never reach the disk (K4/M12).
    assert!(
        output.get("api_key").is_none(),
        "api_key must be dropped from every write"
    );

    // Idempotence: load the saved file, save again → byte-identical output.
    let (reloaded, _) = load_from(&dir);
    assert_eq!(reloaded.outcome, LoadOutcome::Canonical);
    save_to(&dir, &reloaded).expect("second save must succeed");
    assert_eq!(
        dir.read_config(),
        first_save,
        "load → save → load → save must be byte-stable"
    );
}

// ---------------------------------------------------------------------------
// Fixture 3 — envelopes preserved (D-1), notices payload-free
// ---------------------------------------------------------------------------

#[test]
fn fixture_envelopes_stay_byte_identical_and_notices_are_payload_free() {
    let dir = TempDir::new("envelopes");
    dir.write_config(FIXTURE_ENVELOPES);
    let original = parse_object(&dir.read_config());

    let (loaded, notices) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    assert_eq!(
        loaded.base64_fallback_count, 1,
        "D9 count covers stored base64: entries"
    );
    match &loaded.current_key {
        wl_app::CurrentKey::Available { plaintext, .. } => {
            assert_eq!(
                plaintext.expose(),
                "lead-secret",
                "decryptable slot must yield its key"
            )
        }
        _ => panic!("the decryptable `custom` slot must be Available"),
    }

    // A6 E3: typed, user-visible notices — vendor ids and counts only.
    assert!(
        notices
            .iter()
            .any(|line| line.contains("SecretDecryptFailed")),
        "undecryptable legacy blob must surface a typed notice: {notices:?}"
    );
    assert!(
        notices
            .iter()
            .any(|line| line.contains("Base64FallbackUsed { count: 1 }")),
        "D9 must surface exactly one count: {notices:?}"
    );
    for secret_fragment in [
        "legacy-garbage-payload",
        "not-a-real-blob",
        "aGVsbG8td29ybGQ",
        "6c6561642d736563726574",
        "cGF5bG9hZC1ieXRlcw",
    ] {
        for line in &notices {
            assert!(
                !line.contains(secret_fragment),
                "notice leaked envelope material `{secret_fragment}`: {line}"
            );
        }
    }

    save_to(&dir, &loaded).expect("save to a temp dir must succeed");
    let first_save = dir.read_config();
    let output = parse_object(&first_save);

    // D-1 / A3 §7.2: EVERY envelope is byte-identical after load → save,
    // including the ones that could not be decrypted.
    let original_slots = original.stored_envelope_map("api_keys_protected");
    let output_slots = output.stored_envelope_map("api_keys_protected");
    assert_eq!(
        original_slots.len(),
        3,
        "all three vendor slots must survive"
    );
    for (vendor, state) in &original_slots {
        let round_tripped = output_slots.iter().find(|(name, _)| name == vendor);
        assert_eq!(
            round_tripped.map(|(_, value)| value),
            Some(state),
            "slot `{vendor}` must round-trip byte-identically"
        );
    }
    assert_eq!(
        output.get("api_key_protected"),
        original.get("api_key_protected"),
        "undecryptable legacy blob must be re-emitted verbatim"
    );
    assert_eq!(
        output.get("unknown_secret_holder"),
        original.get("unknown_secret_holder"),
        "envelope-looking unknown key must round-trip verbatim"
    );

    // Byte-stability with a permanently undecryptable slot (D-1 invariant).
    let (reloaded, _) = load_from(&dir);
    save_to(&dir, &reloaded).expect("second save must succeed");
    assert_eq!(
        dir.read_config(),
        first_save,
        "a load→save cycle with no user edit must be byte-stable"
    );
}

// ---------------------------------------------------------------------------
// Fixture 6 — corrupt input never rewrites the file
// ---------------------------------------------------------------------------

#[test]
fn fixture_corrupt_json_never_rewrites_the_file() {
    let dir = TempDir::new("corrupt");
    let original = dir.write_config(FIXTURE_MALFORMED);

    let (loaded, notices) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Corrupt);
    assert_eq!(
        loaded.view,
        default_config(),
        "corrupt input degrades to defaults"
    );
    assert_eq!(
        dir.read_config(),
        original,
        "the corrupt file must stay byte-identical — load never rewrites"
    );
    assert_eq!(
        dir.entries(),
        vec!["config.json".to_string()],
        "no temp file may appear"
    );
    assert!(
        notices
            .iter()
            .any(|line| line.contains("ConfigParseFailed")),
        "parse failure must be surfaced: {notices:?}"
    );
}

#[test]
fn fixture_not_an_object_never_rewrites_the_file() {
    let dir = TempDir::new("not-an-object");
    let original = dir.write_config(FIXTURE_NOT_AN_OBJECT);

    let (loaded, notices) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::NotAnObject);
    assert_eq!(loaded.view, default_config());
    assert_eq!(
        dir.read_config(),
        original,
        "non-object input must not be rewritten"
    );
    assert_eq!(dir.entries(), vec!["config.json".to_string()]);
    assert!(
        notices
            .iter()
            .any(|line| line.contains("ConfigNotAnObject")),
        "non-object input must be surfaced: {notices:?}"
    );
}

#[test]
fn invalid_utf8_never_rewrites_the_file() {
    let dir = TempDir::new("invalid-utf8");
    let original = vec![0xff, 0xfe, 0x7b, 0x22];
    fs::write(dir.path.join("config.json"), &original).expect("fixture written");

    let (loaded, notices) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Corrupt);
    assert_eq!(loaded.view, default_config());
    assert_eq!(
        dir.read_config(),
        original,
        "invalid UTF-8 must not be rewritten"
    );
    assert_eq!(dir.entries(), vec!["config.json".to_string()]);
    assert!(notices
        .iter()
        .any(|line| line.contains("ConfigParseFailed")));
}

#[test]
fn missing_file_yields_defaults_without_creating_anything() {
    let dir = TempDir::new("missing");
    let (loaded, _) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Missing);
    assert_eq!(loaded.view, default_config());
    assert!(
        dir.entries().is_empty(),
        "a read of a missing file must create no file and no directory"
    );
}

// ---------------------------------------------------------------------------
// Fixture 4 — K8 rewrite flag only, file untouched
// ---------------------------------------------------------------------------

#[test]
fn fixture_legacy_plaintext_sets_rewrite_flag_without_writing() {
    let dir = TempDir::new("legacy-plaintext");
    let original = dir.write_config(FIXTURE_LEGACY_PLAINTEXT);

    let (loaded, _) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    assert!(
        loaded.needs_rewrite,
        "a plaintext-only file must raise the K8 one-time rewrite flag"
    );
    assert_eq!(
        loaded.view.get("api_key").and_then(Value::as_str),
        Some("PLAINTEXT-KEY-MATERIAL-DO-NOT-LOG"),
        "the plaintext key is held in memory only"
    );
    assert!(
        loaded.document.get("api_key").is_some(),
        "the document keeps the raw entry — nothing is popped on load"
    );
    // Binding C1: Phase 1 performs NO write on the K8 path — flag only.
    assert_eq!(
        dir.read_config(),
        original,
        "load must leave the file untouched"
    );
    assert_eq!(
        dir.entries(),
        vec!["config.json".to_string()],
        "no write may occur"
    );
}

// ---------------------------------------------------------------------------
// Fixture 5 — M13–M23 + K1 coercion exactly; document stays raw
// ---------------------------------------------------------------------------

#[test]
fn fixture_bad_types_normalize_exactly_and_document_stays_raw() {
    let dir = TempDir::new("bad-types");
    dir.write_config(FIXTURE_BAD_TYPES);
    let (loaded, _) = load_from(&dir);
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    let view = &loaded.view;

    // M20/M22: literal JSON `true` only.
    assert_eq!(
        view.get("gemini_consent"),
        Some(&Value::Bool(false)),
        "M20: 1 is not true"
    );
    assert_eq!(
        view.get("gemini_paid_key_confirmed"),
        Some(&Value::Bool(false)),
        "M22: \"true\" string is not true"
    );
    assert_eq!(
        view.get("first_run_guidance_seen"),
        Some(&Value::Bool(false))
    );

    // M23: only positive integers survive; `bool` is NOT an int.
    let quota = view
        .get("quota_limits")
        .and_then(Value::as_object)
        .expect("map");
    assert_eq!(quota.len(), 1, "x=true, y=0, neg=-3 must be filtered out");
    assert_eq!(quota.get("z"), Some(&Value::from(7)));

    // M21: crash residue drops, known states survive, unknown ids live.
    let models = view
        .get("local_models")
        .and_then(Value::as_object)
        .expect("map");
    assert_eq!(
        models.len(),
        1,
        "\"downloading\" residue and non-strings must drop"
    );
    assert_eq!(
        models.get("known"),
        Some(&Value::String("ready".to_owned()))
    );

    // M13/M14/M15/M18/M19/M16/M17.
    assert_eq!(
        view.get("dictation_mode"),
        Some(&Value::String("live".to_owned())),
        "M13 trims"
    );
    assert_eq!(
        view.get("cleanup_mode"),
        Some(&Value::String("cloud".to_owned())),
        "M14 fails closed"
    );
    assert_eq!(
        view.get("polish_mode"),
        Some(&Value::String("insert".to_owned())),
        "M19 is EXACT"
    );
    assert_eq!(
        view.get("chunked_engine"),
        Some(&Value::String("groq-whisper".to_owned())),
        "M16 trims"
    );
    assert_eq!(
        view.get("model_size"),
        Some(&Value::String("auto".to_owned())),
        "M15 fails closed"
    );
    assert_eq!(
        view.get("chunked_asr_model"),
        Some(&Value::String(String::new())),
        "M17: non-string fails closed"
    );
    assert_eq!(
        view.get("live_engine"),
        Some(&Value::String("openai-realtime".to_owned())),
        "valid enum passes"
    );

    // The document keeps every raw value — normalization is view-only.
    assert_eq!(loaded.document.get("gemini_consent"), Some(&Value::from(1)));
    assert_eq!(
        loaded.document.get("chunked_asr_model"),
        Some(&Value::from(123))
    );
    assert_eq!(
        loaded.document.get("polish_mode"),
        Some(&Value::String(" insert ".to_owned()))
    );

    // Idempotence (M-rules never raise and are stable).
    let mut second_pass = loaded.view.clone();
    normalize_dictation_keys(&mut second_pass);
    assert_eq!(
        second_pass, loaded.view,
        "M13–M23 normalization must be idempotent"
    );
}

// ---------------------------------------------------------------------------
// Fixture 7 — weird numbers load and save without crashing (C-1/R-2 scope)
// ---------------------------------------------------------------------------

#[test]
fn fixture_weird_numbers_load_and_save_without_crash() {
    let dir = TempDir::new("weird-numbers");
    dir.write_config(FIXTURE_WEIRD_NUMBERS);

    let (loaded, _) = load_from(&dir);
    assert_eq!(
        loaded.outcome,
        LoadOutcome::Canonical,
        "out-of-i64 and float literals must load"
    );
    save_to(&dir, &loaded).expect("save must not crash on weird number literals");

    let saved = dir.read_config();
    let reparsed = parse_object(&saved);
    assert!(
        reparsed.get("unknown_int_max").is_some(),
        "unknown keys survive the round-trip structurally (literal fidelity is the WRITE-PATH-ON-PROD gate)"
    );
    assert_eq!(
        dir.entries(),
        vec!["config.json".to_string()],
        "no temp files may remain"
    );
}

// ---------------------------------------------------------------------------
// Atomic writer — complete files only, never a partial or leftover temp
// ---------------------------------------------------------------------------

#[test]
fn atomic_writer_replaces_complete_files_and_leaves_no_temporaries() {
    let dir = TempDir::new("atomicity");
    let store = ConfigStore::for_directory(&dir.path);

    for marker in ["alpha", "beta", "gamma"] {
        let content = format!("{{\"marker\": \"{marker}\"}}\n");
        store
            .write_atomic(content.as_bytes())
            .expect("temp-dir write must be allowed");

        let bytes = dir.read_config();
        let text = String::from_utf8_lossy(&bytes);
        let document = match ConfigDocument::parse_json(&text).expect("file must be complete JSON")
        {
            ParsedConfig::Object(document) => document,
            ParsedConfig::NonObject => panic!("expected an object"),
        };
        assert_eq!(
            document.get("marker"),
            Some(&Value::String(marker.to_owned())),
            "the target must hold exactly the last complete payload"
        );
        assert_eq!(
            dir.entries(),
            vec!["config.json".to_string()],
            "temp files must be cleaned up after every replace"
        );
    }
}
