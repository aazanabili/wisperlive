//! Phase 3 — live end-to-end contract on a TEMP directory: `LoadConfig` →
//! `SaveConfig` with the REAL `PlatformProtector` (user-scope DPAPI on this
//! Windows host) and the REAL atomic `ConfigStore`.
//!
//! Proves, with a real protected secret:
//! * a user-set key is written as an envelope — plaintext never reaches disk;
//! * reload decrypts it (typed `Available` current key);
//! * the load → save → load → save cycle is BYTE-STABLE (A3 §7.2 invariant:
//!   a stored envelope is re-emitted byte-identically once derived);
//! * no temp files survive the atomic writer.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::{
    CurrentKey, DiscardNotices, DomainEvent, LoadConfig, LoadOutcome, NoticePort, SaveConfig,
    SecretProtectorPort,
};
use wl_domain::config::document::API_KEYS_PROTECTED;
use wl_domain::{ConfigDocument, Map, ParsedConfig, SecretEnvelope, SecretString, Value};
use wl_infra_config::ConfigStore;
use wl_protector::PlatformProtector;

const SECRET: &str = "live-e2e-secret-material-9000";
const D1_OPENAI_SECRET: &str = "live-d1-openai-protected-secret";
const UNDECRYPTABLE_DPAPI_SLOT: &str = "dpapi:not-valid-dpapi-blob";

#[derive(Default)]
struct RecordingNotices(Mutex<Vec<DomainEvent>>);

impl RecordingNotices {
    fn events(&self) -> Vec<DomainEvent> {
        self.0.lock().expect("notice lock").clone()
    }
}

impl NoticePort for RecordingNotices {
    fn notify(&self, event: &DomainEvent) {
        self.0.lock().expect("notice lock").push(event.clone());
    }
}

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
            "wl-qa-e2e-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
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

#[test]
fn protected_roundtrip_on_temp_dir_saves_envelopes_and_is_byte_stable() {
    let dir = TempDir::new("protected-roundtrip");
    let store = ConfigStore::for_directory(&dir.path);
    let protector = PlatformProtector;
    let notices = DiscardNotices;

    // 1. Empty temp dir → defaults, nothing written.
    let mut loaded = LoadConfig::new(&store, &protector, &notices).run();
    assert_eq!(
        loaded.outcome,
        LoadOutcome::Missing,
        "empty temp dir must load as missing"
    );
    assert!(dir.entries().is_empty(), "load must not create files");
    assert!(
        matches!(loaded.current_key, CurrentKey::Absent),
        "no key was ever stored"
    );

    // 2. The user sets the key (UserSet is the only fresh-materialize origin).
    loaded.current_key = CurrentKey::Available {
        plaintext: SecretString::new(SECRET),
        origin: wl_domain::SlotOrigin::UserSet,
    };
    SaveConfig::new(&store, &protector)
        .run(&loaded)
        .expect("SaveConfig must succeed against a temp directory");

    let config_path = dir.path.join("config.json");
    let first_save = fs::read(&config_path).expect("config written");
    let first_text = String::from_utf8(first_save.clone()).expect("UTF-8");
    assert!(
        !first_text.contains(SECRET),
        "plaintext must never be written to disk: {first_text}"
    );
    // The platform envelope prefix: dpapi: on Windows, base64: elsewhere.
    let expected_prefix = if cfg!(windows) { "dpapi:" } else { "base64:" };
    assert!(
        first_text.contains(expected_prefix),
        "disk content must carry the {expected_prefix} envelope"
    );
    assert_eq!(
        dir.entries(),
        vec!["config.json".to_string()],
        "the atomic writer must leave no temp file behind"
    );

    // 3. Reload with the real protector: the stored envelope decrypts.
    let reloaded = LoadConfig::new(&store, &protector, &notices).run();
    assert_eq!(
        reloaded.outcome,
        LoadOutcome::Canonical,
        "the saved file must load"
    );
    match &reloaded.current_key {
        CurrentKey::Available { plaintext, .. } => {
            assert_eq!(
                plaintext.expose(),
                SECRET,
                "the live envelope must decrypt on reload"
            )
        }
        _ => panic!("a decryptable current slot must be Available"),
    }

    // 4. Byte-stability: saving the reloaded document (no user edit) must
    //    reproduce the file byte-for-byte — A3 §7.2 / D-1.
    SaveConfig::new(&store, &protector)
        .run(&reloaded)
        .expect("second save must succeed");
    let second_save = fs::read(&config_path).expect("config re-read");
    assert_eq!(
        first_save, second_save,
        "load → save → load → save must be byte-stable with a real protector"
    );
    assert!(
        !String::from_utf8_lossy(&second_save).contains(SECRET),
        "still no plaintext after the second save"
    );
    assert_eq!(dir.entries(), vec!["config.json".to_string()]);
}

#[test]
fn live_platform_protector_d1_fail_closed_preserves_undecryptable_and_valid_slots() {
    let dir = TempDir::new("d1-fail-closed");
    let store = ConfigStore::for_directory(&dir.path);
    let protector = PlatformProtector;
    let notices = RecordingNotices::default();

    // 1. Protect a real slot (`openai`) using the live PlatformProtector.
    let openai_envelope = protector
        .protect(&SecretString::new(D1_OPENAI_SECRET))
        .expect("PlatformProtector must protect synthetic secret on this host")
        .raw()
        .to_owned();
    let expected_prefix = if cfg!(windows) { "dpapi:" } else { "base64:" };
    assert!(
        openai_envelope.starts_with(expected_prefix),
        "live slot must use platform envelope prefix `{expected_prefix}`"
    );

    // 2. Write a canonical config with the live `openai` slot, an intentionally
    //    undecryptable active `custom` slot, and an unknown JSON key.
    let mut slots = Map::new();
    slots.insert("openai".to_owned(), Value::String(openai_envelope.clone()));
    slots.insert(
        "custom".to_owned(),
        Value::String(UNDECRYPTABLE_DPAPI_SLOT.to_owned()),
    );
    let unknown_value = Value::Object(
        [
            ("flag".to_owned(), Value::Bool(true)),
            ("note".to_owned(), Value::String("keep-verbatim".to_owned())),
        ]
        .into_iter()
        .collect(),
    );
    let mut initial = Map::new();
    initial.insert("provider".to_owned(), Value::String("custom".to_owned()));
    initial.insert(API_KEYS_PROTECTED.to_owned(), Value::Object(slots));
    initial.insert("unknown_d1_extension".to_owned(), unknown_value.clone());

    let initial_bytes = wl_domain::config::ordering::serialize_json(&Value::Object(initial))
        .expect("initial config JSON must serialize")
        + "\n";
    fs::write(dir.path.join("config.json"), initial_bytes.as_bytes())
        .expect("seed config.json must write to temp dir");

    // 3. LoadConfig must fail closed (CurrentKey::Unavailable), emit a
    //    payload-free SecretDecryptFailed notice for "custom", and preserve
    //    both raw envelopes verbatim.
    let loaded = LoadConfig::new(&store, &protector, &notices).run();
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    assert_eq!(loaded.vendor, "custom");
    assert!(
        matches!(loaded.current_key, CurrentKey::Unavailable),
        "D-1: undecryptable active slot must yield CurrentKey::Unavailable"
    );

    let events = notices.events();
    assert!(
        events.contains(&DomainEvent::SecretDecryptFailed {
            vendor: "custom".to_owned()
        }),
        "expected SecretDecryptFailed {{ vendor: \"custom\" }}, got {events:?}"
    );
    for event in &events {
        let rendered = format!("{event:?}");
        for forbidden in [
            "not-valid-dpapi-blob",
            "dpapi:",
            D1_OPENAI_SECRET,
            openai_envelope.as_str(),
        ] {
            assert!(
                !rendered.contains(forbidden),
                "D11: DomainEvent notice leaked `{forbidden}`: {rendered}"
            );
        }
    }

    let doc_slots = loaded.document.stored_envelope_map(API_KEYS_PROTECTED);
    assert_eq!(
        doc_slots,
        vec![
            (
                "openai".to_owned(),
                wl_domain::StoredEnvelope::Present(SecretEnvelope::new(openai_envelope.clone())),
            ),
            (
                "custom".to_owned(),
                wl_domain::StoredEnvelope::Present(SecretEnvelope::new(
                    UNDECRYPTABLE_DPAPI_SLOT.to_owned()
                )),
            ),
        ],
        "D-1: LoadConfig must preserve raw envelopes verbatim"
    );
    assert_eq!(
        loaded.document.get("unknown_d1_extension"),
        Some(&unknown_value)
    );

    // 4. SaveConfig must preserve both envelopes and the unknown key
    //    byte-identically, with zero plaintext written to disk.
    SaveConfig::new(&store, &protector)
        .run(&loaded)
        .expect("SaveConfig must succeed on temp dir");
    assert_eq!(
        dir.entries(),
        vec!["config.json".to_string()],
        "atomic writer must leave no temp files behind"
    );

    let saved_text = fs::read_to_string(dir.path.join("config.json")).expect("saved file readable");
    assert!(
        !saved_text.contains(D1_OPENAI_SECRET),
        "plaintext secret must never reach disk"
    );
    let reparsed = match ConfigDocument::parse_json(&saved_text).expect("saved config must parse") {
        ParsedConfig::Object(doc) => doc,
        ParsedConfig::NonObject => panic!("saved config must be a JSON object"),
    };
    assert!(
        reparsed.get("api_key").is_none(),
        "plaintext api_key must never be written to disk"
    );
    assert_eq!(
        reparsed.get("unknown_d1_extension"),
        Some(&unknown_value),
        "unknown key must survive SaveConfig byte-identically"
    );
    let saved_slots = reparsed.stored_envelope_map(API_KEYS_PROTECTED);
    assert_eq!(
        saved_slots, doc_slots,
        "both raw envelopes must survive SaveConfig byte-identically"
    );

    // Verify the preserved live `openai` slot is still decryptable.
    let decrypted_openai = protector
        .unprotect(&SecretEnvelope::new(openai_envelope))
        .expect("live openai slot must still decrypt after round-trip");
    assert_eq!(decrypted_openai.expose(), D1_OPENAI_SECRET);
}
