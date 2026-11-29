//! Phase 3 — application-layer contracts (binding C1 at the PORT level):
//! `LoadConfig` must never call the write side of `ConfigStorePort` for ANY
//! outcome (including the K8 rewrite flag), notices stay payload-free, and a
//! save through the port emits parseable, envelope-only disk content.
//!
//! The store is an in-memory double: the write counter is the assertion, so
//! no filesystem (and certainly no production path) is involved.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use wl_app::{
    ConfigStorePort, CurrentKey, DomainEvent, LoadConfig, LoadOutcome, NoticePort, ProtectError,
    SaveConfig, SaveError, SecretProtectorPort, StoreError, UnprotectError,
};
use wl_domain::config::document::{API_KEYS_PROTECTED, API_KEY_PROTECTED_LEGACY};
use wl_domain::{ConfigDocument, ParsedConfig, SecretEnvelope, SecretString, SlotOrigin};

/// In-memory `ConfigStorePort` double with a hermetic (empty) legacy
/// discovery list and call counters on every mutating entry point.
struct MemoryStore {
    bytes: Mutex<Option<Vec<u8>>>,
    write_calls: AtomicUsize,
    no_overwrite_calls: AtomicUsize,
}

impl MemoryStore {
    fn with_bytes(bytes: &[u8]) -> Self {
        Self {
            bytes: Mutex::new(Some(bytes.to_vec())),
            write_calls: AtomicUsize::new(0),
            no_overwrite_calls: AtomicUsize::new(0),
        }
    }

    fn empty() -> Self {
        Self {
            bytes: Mutex::new(None),
            write_calls: AtomicUsize::new(0),
            no_overwrite_calls: AtomicUsize::new(0),
        }
    }

    fn stored(&self) -> Option<Vec<u8>> {
        self.bytes.lock().expect("store lock").clone()
    }

    fn writes(&self) -> usize {
        self.write_calls.load(Ordering::SeqCst) + self.no_overwrite_calls.load(Ordering::SeqCst)
    }
}

impl ConfigStorePort for MemoryStore {
    fn read_bytes(&self) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.stored())
    }

    fn read_legacy_bytes(&self, _path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(None) // hermetic: no exe-dir/cwd probing inside tests
    }

    fn write_atomic(&self, bytes: &[u8]) -> Result<(), StoreError> {
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        *self.bytes.lock().expect("store lock") = Some(bytes.to_vec());
        Ok(())
    }

    fn write_atomic_no_overwrite(&self, bytes: &[u8]) -> Result<bool, StoreError> {
        self.no_overwrite_calls.fetch_add(1, Ordering::SeqCst);
        *self.bytes.lock().expect("store lock") = Some(bytes.to_vec());
        Ok(true)
    }

    fn legacy_candidates(&self) -> Vec<PathBuf> {
        Vec::new()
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
            Err(UnprotectError::DecryptFailed)
        }
    }
}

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

#[test]
fn load_never_calls_the_write_side_for_any_outcome() {
    // (a) Corrupt input.
    let corrupt = MemoryStore::with_bytes(b"{\"broken\": ");
    let protector = MockProtector;
    let notices = RecordingNotices::default();
    let loaded = LoadConfig::new(&corrupt, &protector, &notices).run();
    assert_eq!(loaded.outcome, LoadOutcome::Corrupt);
    assert_eq!(corrupt.writes(), 0, "a corrupt load must never write");

    // (b) Valid file that raises the K8 rewrite FLAG — the flag must stay a
    //     flag (binding C1): zero write-side calls despite needs_rewrite.
    let legacy_plaintext =
        MemoryStore::with_bytes(b"{\"api_key\": \"plaintext-material\", \"provider\": \"groq\"}");
    let loaded = LoadConfig::new(&legacy_plaintext, &protector, &notices).run();
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    assert!(
        loaded.needs_rewrite,
        "K8 flag must be raised for a plaintext file"
    );
    assert_eq!(
        corrupt.writes() + legacy_plaintext.writes(),
        0,
        "LoadConfig must never reach ConfigStorePort::write_* — not even with needs_rewrite"
    );

    // (c) Missing file.
    let missing = MemoryStore::empty();
    let loaded = LoadConfig::new(&missing, &protector, &notices).run();
    assert_eq!(loaded.outcome, LoadOutcome::Missing);
    assert_eq!(
        missing.writes(),
        0,
        "a missing-file load must create nothing"
    );
}

#[test]
fn decrypt_failure_surfaces_payload_free_notices_and_keeps_document_bytes() {
    let input = format!(
        "{{\"provider\": \"custom\", \"{API_KEYS_PROTECTED}\": {{\"custom\": \
         \"dpapi:ENVELOPE-SECRET-BYTES\"}}, \"{API_KEY_PROTECTED_LEGACY}\": \
         \"dpapi:LEGACY-SECRET-BYTES\"}}"
    );
    let store = MemoryStore::with_bytes(input.as_bytes());
    let protector = MockProtector;
    let notices = RecordingNotices::default();

    let loaded = LoadConfig::new(&store, &protector, &notices).run();
    assert_eq!(loaded.outcome, LoadOutcome::Canonical);
    assert!(
        matches!(loaded.current_key, CurrentKey::Unavailable),
        "an undecryptable current slot must yield Unavailable — never a silent \"\""
    );

    // D-1: the raw envelope bytes stay in the document (no pop, no clobber).
    let slots = loaded.document.stored_envelope_map(API_KEYS_PROTECTED);
    assert_eq!(
        slots.len(),
        1,
        "the stored slot must survive a failed decrypt"
    );
    assert!(matches!(slots[0].1, wl_domain::StoredEnvelope::Present(_)));

    let lines = notices.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("SecretDecryptFailed")),
        "a typed notice must surface: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("vendor: \"custom\"")),
        "notices carry the derived vendor id: {lines:?}"
    );
    for fragment in ["ENVELOPE-SECRET-BYTES", "LEGACY-SECRET-BYTES", "dpapi:"] {
        for line in &lines {
            assert!(
                !line.contains(fragment),
                "notice leaked `{fragment}`: {line}"
            );
        }
    }

    // And the failed load still wrote nothing.
    assert_eq!(store.writes(), 0);
}

#[test]
fn save_through_the_port_emits_parseable_envelope_only_content() {
    let store = MemoryStore::empty();
    let protector = MockProtector;
    let notices = RecordingNotices::default();
    let mut loaded = LoadConfig::new(&store, &protector, &notices).run();
    assert_eq!(loaded.outcome, LoadOutcome::Missing);

    // A user setting the key (the only path that materializes a fresh blob).
    loaded.current_key = CurrentKey::Available {
        plaintext: SecretString::new("app-secret-material"),
        origin: SlotOrigin::UserSet,
    };

    SaveConfig::new(&store, &protector)
        .run(&loaded)
        .expect("a save through the port must succeed");
    assert_eq!(store.writes(), 1, "exactly one atomic write");

    let bytes = store.stored().expect("content written");
    let text = String::from_utf8(bytes).expect("UTF-8");
    assert!(
        !text.contains("app-secret-material"),
        "plaintext must never reach disk: {text}"
    );
    assert!(
        text.contains("mock:"),
        "the slot must hold an envelope: {text}"
    );

    let document = match ConfigDocument::parse_json(&text).expect("written content must parse") {
        ParsedConfig::Object(document) => document,
        ParsedConfig::NonObject => panic!("expected object"),
    };
    // K4 dual-write: current slot + legacy mirror.
    let slots = document.stored_envelope_map(API_KEYS_PROTECTED);
    assert_eq!(slots.len(), 1, "K4 must write the current vendor slot");
    assert!(
        document.get(API_KEY_PROTECTED_LEGACY).is_some(),
        "K4 must write the legacy mirror"
    );
    assert!(
        document.get("api_key").is_none(),
        "plaintext key must be dropped from disk"
    );

    // Typed error mapping for the production refusal (behavioral, no I/O).
    assert_eq!(
        SaveError::from(StoreError::ProductionWriteForbidden),
        SaveError::ProductionWriteForbidden
    );
    assert_eq!(
        SaveError::from(StoreError::DirectoryUnavailable),
        SaveError::ProductionWriteForbidden,
        "an unresolvable production dir must also fail closed as a forbidden save"
    );
}
