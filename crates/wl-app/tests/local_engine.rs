//! A6 §5 — `LocalEngine` headless contract suite (Tier 3, QA-owned).
//!
//! QA-owned test-only file: it edits no production source, no governance, no
//! dependency manifest, and it performs NO network I/O — every provider
//! exchange is served by the scripted [`FakeGateway`] below, so no live
//! provider is ever contacted (no DNS, no socket, no key) and no model file
//! is ever fetched (the store fixtures are local temp directories created by
//! the test itself).
//!
//! The three headline proofs demanded of this slice:
//! * **NV-RS10-01** — a stage-2 (cleanup) FAILURE of `process` propagates as
//!   `Err`; raw stage-1 text can NEVER surface as `Ok`.
//! * **D7 never-fetch / never-create** — a missing model fails closed with
//!   `ModelNotDownloaded` and the store directory tree is byte-for-byte
//!   unchanged afterwards (an absent store dir is not even created).
//! * **D8 feature-off probe** — a failed backend probe leaves the engine NOT
//!   armed; `process` then answers `NotStarted` (the real feature-OFF adapter
//!   verdict itself is pinned in `crates/wl-asr/tests/port_adapter.rs`).
//! * **D6 quota admission** — an exhausted session gate answers
//!   `QuotaExhausted` with ZERO ASR and ZERO gateway calls, before the
//!   consent gate; a consent refusal KEEPS the pre-dispatch reservation.
//!
//! Scope fence: behaviour vectors ONLY. No row of
//! `docs/parity/RUST_PARITY_CHECKLIST.md` is opened or marked here and no
//! quality/latency verdict is produced.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use wl_app::usecases::cleanup::OLLAMA_BASE_URL;
use wl_app::usecases::local_engine::ENGINE_ID;
use wl_app::usecases::quota_gate::{QuotaGate, SharedQuotaGate};
use wl_app::{
    AsrEnginePort, AsrFailure, LocalEngine, LocalEngineConfig, LocalError, ModelManifest,
    ModelVerifyError, VerifiedModelStorePort,
};
use wl_domain::dictation::{EmissionKind, SegmentIn};
use wl_domain::pcm::pcm16_to_samples;
use wl_domain::quota::WINDOW_DAY;
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::{rust_default_manifest, Map, Value};

/// TEST SENTINEL — never a live credential; proves key material can never be
/// observed in a rendered string (D11 / §5(p)).
const SENTINEL_KEY: &str = "sk-qa-sentinel-9f3c1a7e";

/// Synthetic transcript — never real user speech; distinct from every error
/// copy so an accidental raw-text fallback is unmistakable.
const RAW_TEXT: &str = "  raw-stage-one-text  ";

/// What the ASR seam yields verbatim (the stage-1 product).
const TRIMMED_RAW: &str = "raw-stage-one-text";

/// A stage-2 product clearly DISTINCT from `TRIMMED_RAW`, so "did cleanup
/// run?" and "did raw leak?" are separately observable.
const CLEANED_TEXT: &str = "cleaned-stage-two-text";

// --- deterministic RTF measurement -----------------------------------------

/// The double burns at least this long inside `transcribe_pcm16`, so
/// `elapsed / audio_seconds` is STRICTLY positive by construction (an
/// unconstrained `Instant` delta could measure as exactly `0.0` on a loaded
/// host, which would make the RTF vectors timing-dependent).
const MIN_DECODE_SPIN: Duration = Duration::from_micros(500);

/// `audio_seconds` values chosen two HUNDRED orders of magnitude apart: a
/// ratio measured over `TINY_AUDIO` is >= ~5e296 and over `HUGE_AUDIO` is
/// <= ~1e-303, so "is the mean still dominated by the oldest samples?"
/// becomes a gap no timer jitter can bridge.
const TINY_AUDIO: f64 = 1e-300;
const HUGE_AUDIO: f64 = 1e300;

// --- the scripted outbound doubles -----------------------------------------

/// One recorded `transcribe_pcm16` dispatch.
#[derive(Debug, Clone, PartialEq)]
struct TranscribeCall {
    model_path: PathBuf,
    samples: Vec<i16>,
}

/// `AsrEnginePort` double: records probes/transcribes and replays a scripted
/// result. An UNSCRIPTED transcribe panics, which is how "the consent gate
/// must fire BEFORE ASR" is enforced from outside the engine.
#[derive(Default)]
struct FakeAsr {
    probes: Mutex<usize>,
    probe_script: Mutex<VecDeque<Result<(), AsrFailure>>>,
    transcribes: Mutex<Vec<TranscribeCall>>,
    transcribe_script: Mutex<VecDeque<Result<String, AsrFailure>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FakeAsr {
    /// Script verdicts for `probe_backend`; an EMPTY queue means the default
    /// "backend present" verdict (the interesting failure is scripted).
    fn with_probes(self, results: Vec<Result<(), AsrFailure>>) -> Self {
        *lock(&self.probe_script) = results.into();
        self
    }

    fn with_transcribes(self, results: Vec<Result<String, AsrFailure>>) -> Self {
        *lock(&self.transcribe_script) = results.into();
        self
    }

    fn probe_count(&self) -> usize {
        *lock(&self.probes)
    }

    fn transcribe_calls(&self) -> Vec<TranscribeCall> {
        lock(&self.transcribes).clone()
    }

    fn transcribe_count(&self) -> usize {
        lock(&self.transcribes).len()
    }
}

impl AsrEnginePort for FakeAsr {
    fn probe_backend(&self) -> Result<(), AsrFailure> {
        {
            let mut probes = lock(&self.probes);
            *probes += 1;
        }
        // Default verdict: backend present — only the FAILING probes are
        // scripted explicitly by the vectors that need them.
        lock(&self.probe_script).pop_front().unwrap_or(Ok(()))
    }

    fn transcribe_pcm16(
        &self,
        model_path: &Path,
        samples_16k_mono: &[i16],
    ) -> Result<String, AsrFailure> {
        // Deterministic strictly-positive decode time (see MIN_DECODE_SPIN).
        let deadline = Instant::now() + MIN_DECODE_SPIN;
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        lock(&self.transcribes).push(TranscribeCall {
            model_path: model_path.to_path_buf(),
            samples: samples_16k_mono.to_vec(),
        });
        lock(&self.transcribe_script)
            .pop_front()
            .expect("UNSCRIPTED transcribe_pcm16 — a stage this test forbids ran")
    }
}

/// One recorded `chat_completion` dispatch.
#[derive(Debug, Clone, PartialEq)]
struct ChatCall {
    base_url: String,
    key_present: bool,
    payload: Value,
}

/// One recorded `probe_presence` dispatch.
#[derive(Debug, Clone, PartialEq)]
struct ProbeCall {
    base_url: String,
    timeout: Duration,
}

/// `ProviderGatewayPort` double (the `chunked_engine.rs` pattern): records
/// every call and replays a scripted result; ANY unscripted call panics.
#[derive(Default)]
struct FakeGateway {
    chat: Mutex<Vec<ChatCall>>,
    probes: Mutex<Vec<ProbeCall>>,
    chat_script: Mutex<VecDeque<Result<Value, AttemptFailure<ProviderReject>>>>,
    probe_script: Mutex<VecDeque<Result<(), wl_app::PresenceError>>>,
}

impl FakeGateway {
    fn with_chat(self, results: Vec<Result<Value, AttemptFailure<ProviderReject>>>) -> Self {
        *lock(&self.chat_script) = results.into();
        self
    }

    fn with_probes(self, results: Vec<Result<(), wl_app::PresenceError>>) -> Self {
        *lock(&self.probe_script) = results.into();
        self
    }

    fn chat_calls(&self) -> Vec<ChatCall> {
        lock(&self.chat).clone()
    }

    fn probe_calls(&self) -> Vec<ProbeCall> {
        lock(&self.probes).clone()
    }

    fn total_calls(&self) -> usize {
        lock(&self.chat).len() + lock(&self.probes).len()
    }
}

impl wl_app::ProviderGatewayPort for FakeGateway {
    fn chat_completion(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        payload: &Value,
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        let mut calls = lock(&self.chat);
        calls.push(ChatCall {
            base_url: base_url.to_owned(),
            key_present: api_key.is_some_and(|key| !key.is_empty()),
            payload: payload.clone(),
        });
        let attempt = calls.len();
        drop(calls);
        lock(&self.chat_script)
            .pop_front()
            .unwrap_or_else(|| panic!("UNSCRIPTED chat_completion #{attempt} to {base_url}"))
    }

    fn transcribe_multipart(
        &self,
        _base_url: &str,
        _api_key: Option<&str>,
        _fields: &[(&str, &str)],
        _file_part: (&str, &str, &str, &[u8]),
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        panic!("the local slice never transcribes over HTTP (D7: the store is the only source)")
    }

    fn probe_presence(
        &self,
        base_url: &str,
        timeout: Duration,
    ) -> Result<(), wl_app::PresenceError> {
        lock(&self.probes).push(ProbeCall {
            base_url: base_url.to_owned(),
            timeout,
        });
        let attempt = lock(&self.probes).len();
        lock(&self.probe_script).pop_front().unwrap_or_else(|| {
            panic!("UNSCRIPTED probe_presence #{attempt} to {base_url} — no presence probe was expected")
        })
    }
}

// --- response builders ------------------------------------------------------

/// A well-formed chat-completion body carrying `text`.
fn completion_value(text: &str) -> Value {
    let mut message = Map::new();
    message.insert("role".to_owned(), Value::String("assistant".to_owned()));
    message.insert("content".to_owned(), Value::String(text.to_owned()));
    let mut choice = Map::new();
    choice.insert("message".to_owned(), Value::Object(message));
    let mut root = Map::new();
    root.insert(
        "choices".to_owned(),
        Value::Array(vec![Value::Object(choice)]),
    );
    Value::Object(root)
}

/// A body `completion_text` must reject as Unexpected (no usable content).
fn shapeless_completion() -> Value {
    let mut root = Map::new();
    root.insert("choices".to_owned(), Value::Array(Vec::new()));
    Value::Object(root)
}

/// A body whose content is blank — `completion_text` reports `Empty`, which
/// stage 2 maps to `UnexpectedResponse` (a blank answer is NEVER a licence to
/// fall back to the raw text).
fn blank_completion() -> Value {
    let mut message = Map::new();
    message.insert("role".to_owned(), Value::String("assistant".to_owned()));
    message.insert("content".to_owned(), Value::String("   ".to_owned()));
    let mut choice = Map::new();
    choice.insert("message".to_owned(), Value::Object(message));
    let mut root = Map::new();
    root.insert(
        "choices".to_owned(),
        Value::Array(vec![Value::Object(choice)]),
    );
    Value::Object(root)
}

type GatewayVerdict = Result<Value, AttemptFailure<ProviderReject>>;

fn http_reject(status: u16) -> GatewayVerdict {
    Err(AttemptFailure::Definitive(ProviderReject::HttpStatus(
        status,
    )))
}

fn transport_timeout() -> GatewayVerdict {
    Err(AttemptFailure::Transport(ProviderReject::Timeout))
}

// --- fixtures ---------------------------------------------------------------

/// Synthetic s16le PCM: 4 samples with hand-computed expectations (so the
/// assertion does not reuse the function under test).
fn sample_pcm() -> Vec<u8> {
    vec![0x01, 0x02, 0x03, 0x04, 0xFF, 0x7F, 0x00, 0x80]
}

fn expected_samples() -> Vec<i16> {
    vec![0x0201, 0x0403, 32_767, i16::MIN]
}

fn segment(seq: i64) -> SegmentIn {
    SegmentIn {
        segment_seq: seq,
        pcm16: sample_pcm(),
        speech_start_s: 0.0,
        speech_end_s: 1.0,
        audio_seconds: 1.0,
    }
}

/// A segment whose `audio_seconds` is exactly zero (records no RTF sample).
fn silent_segment(seq: i64) -> SegmentIn {
    SegmentIn {
        audio_seconds: 0.0,
        ..segment(seq)
    }
}

/// An isolated temp tree (no `tempfile` crate exists in this workspace and
/// adding one would require a manifest edit, which is outside QA's scope).
struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "wl-qa-local-{}-{unique}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("the QA temp root must be creatable");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    /// A path INSIDE the temp tree that does not exist yet.
    fn absent_child(&self, label: &str) -> PathBuf {
        self.root.join(label)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Recursive listing of `root` as sorted RELATIVE paths; an absent root is
/// the empty listing (and must STAY absent after a failed `start`).
fn list_tree(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if root.is_dir() {
        collect(root, root, &mut found);
    }
    found.sort();
    found
}

fn collect(root: &Path, directory: &Path, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        found.push(relative.to_string_lossy().replace('\\', "/"));
        if path.is_dir() {
            collect(root, &path, found);
        }
    }
}

/// Materialise `<root>/<model_id>/<file>` (a local fixture — the test NEVER
/// downloads anything; the bytes are meaningless and never parsed here).
fn materialise_model(root: &Path, model_id: &str, model_file: &str) {
    let directory = root.join(model_id);
    fs::create_dir_all(&directory).expect("the local fixture dir must be creatable");
    fs::write(directory.join(model_file), b"QA-FIXTURE-NOT-A-REAL-MODEL")
        .expect("the local fixture file must be writable");
}

/// A baseline config: `fast` tier, cleanup `off`, non-Gemini provider.
fn local_config(root: &Path) -> LocalEngineConfig {
    LocalEngineConfig {
        model_size: "fast".to_owned(),
        model_store_dir: root.to_string_lossy().into_owned(),
        cleanup_mode: "off".to_owned(),
        cleanup_model: String::new(),
        post_model: "gpt-4o-mini".to_owned(),
        target_language: String::new(),
        provider_id: "openai".to_owned(),
        provider_base_url: "https://api.openai.com/v1".to_owned(),
        gemini_enabled: false,
        api_keys: BTreeMap::new(),
    }
}

// --- session quota gate (A6 D6 admission seam) -------------------------------

/// Build a session [`SharedQuotaGate`] over the INJECTED fake clock (epoch
/// `0` — never `std::time`, so every verdict here is deterministic) with the
/// given session engine id and `limit_overrides` (`"<engine>.<window>"` → a
/// positive integer budget; absent / ≤0 / non-integer → `-1` = unknown, so
/// the window never blocks).
fn gate_for(engine_id: &str, overrides: Map<String, Value>) -> SharedQuotaGate {
    Arc::new(Mutex::new(QuotaGate::for_session(
        engine_id.to_owned(),
        &overrides,
        Arc::new(|| 0_i64),
    )))
}

/// The CONSTRUCTOR-RIPPLE baseline gate (proposal a6-quota-wire §7.7): the
/// session's OWN `local` id over EMPTY overrides, so every window is `-1`
/// (unknown budget → `check_admission` never blocks) and the local
/// skip-charge rule (N-W3) accrues nothing — every pre-existing vector's
/// expectation is unchanged. The id/unit/limit-sensitive vectors below build
/// their own explicit gates.
fn open_gate() -> SharedQuotaGate {
    gate_for(ENGINE_ID, Map::new())
}

/// One `"<engine>.<window>"` → positive-integer budget override map.
fn limit_overrides(key: &str, limit: i64) -> Map<String, Value> {
    let mut overrides = Map::new();
    overrides.insert(key.to_owned(), Value::from(limit));
    overrides
}

/// Read ONE window's `used` straight from the gate's ledger — the only
/// observable evidence that a reserve pair charged (or refused without
/// charging); engines can never read the ledger back.
fn window_used(gate: &SharedQuotaGate, engine_id: &str, window_id: &str) -> i64 {
    let guard = lock(gate);
    let ledger = guard.snapshot();
    let engine = ledger
        .engines
        .get(engine_id)
        .expect("the gate owns exactly its own engine row");
    engine
        .windows
        .iter()
        .find(|window| window.window_id == window_id)
        .expect("the engine profile pins this window id")
        .used
}

/// Start an engine whose store fixture already holds the `fast` tier model.
fn started<'a>(
    asr: &'a FakeAsr,
    gateway: &'a FakeGateway,
    root: &Path,
) -> LocalEngine<'a, FakeAsr, FakeGateway> {
    materialise_model(root, "whisper-base", "ggml-base.bin");
    let mut engine = LocalEngine::new(asr, gateway, open_gate());
    engine
        .start(local_config(root))
        .expect("probe ok + model present must arm the engine");
    engine
}

/// Assert the NV-RS10-01 shape: a stage-2 failure is an `Err` carrying the
/// expected class — an `Ok` here means raw text escaped and the test fails.
fn assert_err_is(
    outcome: &Result<Vec<wl_domain::dictation::EmissionOut>, LocalError>,
    expected: &LocalError,
    context: &str,
) {
    match outcome {
        Ok(emissions) => panic!(
            "{context}: stage-2 FAILED but `process` returned Ok with {} emission(s) \
             (NV-RS10-01 forbids any raw-text rescue)",
            emissions.len()
        ),
        Err(error) => assert_eq!(error, expected, "{context}"),
    }
}

// ============================================================================
// start() — D8 probe first, D7 never-fetch store (§5 a, b, c)
// ============================================================================

/// §5(a): a FAILED backend probe must leave the engine NOT armed, before any
/// state, model lookup, or store touch happens.
#[test]
fn probe_failure_leaves_the_engine_not_started() {
    let tree = TempTree::new("probe-fail");
    let asr = FakeAsr::default().with_probes(vec![Err(AsrFailure::BackendUnavailable)]);
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());

    let before = list_tree(tree.path());
    let outcome = engine.start(local_config(tree.path()));

    assert_eq!(outcome, Err(LocalError::BackendUnavailable));
    assert_eq!(asr.probe_count(), 1, "exactly one probe attempt");
    assert_eq!(
        asr.transcribe_count(),
        0,
        "no decode may follow a failed probe"
    );
    assert_eq!(engine.model_id(), "", "nothing was resolved");
    assert_eq!(
        list_tree(tree.path()),
        before,
        "a failed probe never touches the store"
    );
    // D8: the engine stays NOT started, so `process` answers NotStarted.
    let outcome = engine.process(&segment(1));
    assert_eq!(outcome, Err(LocalError::NotStarted));
    assert_eq!(asr.transcribe_count(), 0);
}

/// §5(b) HEADLINE: a missing model fails closed and the store tree is
/// COMPLETELY unchanged afterwards — no directory, no file, no download (D7).
#[test]
fn missing_model_fails_closed_and_never_creates_or_deletes_a_store_entry() {
    let tree = TempTree::new("missing-model");
    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());

    let before = list_tree(tree.path());
    assert!(before.is_empty(), "fixture must start empty: {before:?}");
    let outcome = engine.start(local_config(tree.path()));

    assert_eq!(
        outcome,
        Err(LocalError::ModelNotDownloaded {
            model_id: "whisper-base".to_owned()
        })
    );
    assert_eq!(
        list_tree(tree.path()),
        before,
        "the store listing must be byte-identical after a failed start (D7 never-fetch)"
    );
    assert_eq!(asr.transcribe_count(), 0, "no decode without a model");
    assert_eq!(engine.model_id(), "", "the engine stays unresolved");
    assert_eq!(engine.process(&segment(1)), Err(LocalError::NotStarted));
}

/// §5(b) second half: an ABSENT store directory is not even created — the
/// engine performs read-only metadata probes and never mkdir/fetches.
#[test]
fn missing_model_never_creates_an_absent_store_directory() {
    let tree = TempTree::new("absent-store");
    let absent = tree.absent_child("never-created-store");
    assert!(!absent.exists(), "precondition: the store does not exist");

    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    let mut config = local_config(tree.path());
    config.model_store_dir = absent.to_string_lossy().into_owned();

    let outcome = engine.start(config);

    assert_eq!(
        outcome,
        Err(LocalError::ModelNotDownloaded {
            model_id: "whisper-base".to_owned()
        })
    );
    assert!(
        !absent.exists(),
        "a missing model must NEVER create the store directory (D7)"
    );
    assert_eq!(asr.transcribe_count(), 0);
}

/// §5(b): the SAME fail-closed verdict for the small tier, and a store that
/// holds an UNRELATED id (the Python CT2 layout) must not match either.
#[test]
fn missing_model_fails_closed_for_the_small_tier_and_ignores_unrelated_ids() {
    let tree = TempTree::new("small-tier-missing");
    // Only a CT2-style artifact exists — it can never satisfy a GGML lookup.
    materialise_model(tree.path(), "faster-whisper-small", "model.bin");

    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    let mut config = local_config(tree.path());
    config.model_size = "standard".to_owned();

    let before = list_tree(tree.path());
    let outcome = engine.start(config);

    assert_eq!(
        outcome,
        Err(LocalError::ModelNotDownloaded {
            model_id: "whisper-small".to_owned()
        })
    );
    assert_eq!(
        list_tree(tree.path()),
        before,
        "the CT2 fixture stays untouched"
    );
    assert_eq!(asr.transcribe_count(), 0);
}

/// §5(c): flat layout resolution arms the engine and exposes `model_id`.
#[test]
fn flat_model_resolution_arms_the_engine_and_exposes_the_tier_id() {
    let tree = TempTree::new("flat");
    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");

    assert_eq!(engine.start(local_config(tree.path())), Ok(()));
    assert_eq!(engine.model_id(), "whisper-base");
    assert_eq!(asr.transcribe_count(), 0, "start never decodes");
}

/// §5(c): version subdirs are tried NEWEST FIRST — and "newest" is
/// LEXICOGRAPHIC-reversed, so `1,10,2` resolves `2`, never `10` (a numeric
/// sort would have picked `10`).
#[test]
fn versioned_store_resolves_the_lexicographically_newest_subdir_first() {
    let tree = TempTree::new("versioned");
    for version in ["1", "10", "2"] {
        materialise_model(
            tree.path(),
            &format!("whisper-base/{version}"),
            "ggml-base.bin",
        );
    }
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());

    assert_eq!(engine.start(local_config(tree.path())), Ok(()));
    assert_eq!(engine.model_id(), "whisper-base");
    assert_eq!(asr.transcribe_count(), 0, "start never decodes");

    // The resolved PATH is what reaches the seam — pinned to the `2` subdir.
    engine
        .process(&segment(1))
        .expect("cleanup `off` emits for a non-empty transcript");
    let calls = asr.transcribe_calls();
    assert_eq!(
        calls[0].model_path,
        tree.path()
            .join("whisper-base")
            .join("2")
            .join("ggml-base.bin"),
        "sorted-then-reversed ordering must pick `2` (lexicographic, NOT numeric)"
    );
}

/// §5(c): a second `start` is IGNORED (Python `if self._model is not None`),
/// including with a DIFFERENT config — and the probe runs exactly once.
#[test]
fn second_start_is_ignored_and_probes_only_once() {
    let tree = TempTree::new("second-start");
    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    materialise_model(tree.path(), "whisper-small", "ggml-small.bin");

    assert_eq!(engine.start(local_config(tree.path())), Ok(()));
    let mut different = local_config(tree.path());
    different.model_size = "standard".to_owned();
    different.cleanup_mode = "cloud".to_owned();
    assert_eq!(engine.start(different), Ok(()), "a second start is IGNORED");

    assert_eq!(
        asr.probe_count(),
        1,
        "the probe ran only for the first start"
    );
    assert_eq!(
        engine.model_id(),
        "whisper-base",
        "the original tier stays resolved"
    );
    assert_eq!(asr.transcribe_count(), 0);
}

// ============================================================================
// lifecycle — §5(d), §5(n)
// ============================================================================

/// §5(d): `process` before `start` and after `close` → `NotStarted`.
#[test]
fn process_before_start_and_after_close_is_not_started() {
    let tree = TempTree::new("lifecycle");
    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());

    // Before any start.
    assert_eq!(engine.process(&segment(1)), Err(LocalError::NotStarted));
    assert_eq!(asr.transcribe_count(), 0);

    // ...and after a close.
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    engine
        .start(local_config(tree.path()))
        .expect("arming must succeed");
    engine.close();
    assert_eq!(engine.process(&segment(2)), Err(LocalError::NotStarted));
    assert_eq!(asr.transcribe_count(), 0, "a closed engine never decodes");
}

/// §5(n): `close` is idempotent (infallible `()`), releases the session
/// state, and keeps `model_id` populated (Python parity).
#[test]
fn close_is_idempotent_and_the_model_id_survives_it() {
    let tree = TempTree::new("close-idempotent");
    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = started(&asr, &gateway, tree.path());
    assert_eq!(engine.model_id(), "whisper-base");

    engine.close();
    engine.close();
    engine.close();

    assert_eq!(
        engine.model_id(),
        "whisper-base",
        "the accessor outlives close"
    );
    assert_eq!(engine.process(&segment(1)), Err(LocalError::NotStarted));
    // A later start may arm it again (nothing is poisoned by closing).
    assert_eq!(engine.start(local_config(tree.path())), Ok(()));
}

// ============================================================================
// process() happy path — §5(e)
// ============================================================================

/// §5(e): exactly ONE final Phrase emission with the decoded samples and the
/// resolved model path reaching the seam — and EMPTY `words` (named
/// divergence §6.1: word timings are never fabricated by the pinned seam).
#[test]
fn happy_path_decodes_the_pcm_and_emits_one_final_phrase_with_empty_words() {
    let tree = TempTree::new("happy");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default();
    let mut engine = started(&asr, &gateway, tree.path());

    let outcome = engine.process(&segment(7));

    let emissions = outcome.expect("cleanup `off` + non-empty raw must emit");
    assert_eq!(emissions.len(), 1, "at most one emission per segment");
    let emission = &emissions[0];
    assert_eq!(
        emission.text, TRIMMED_RAW,
        "the raw text is the product for `off`"
    );
    assert_eq!(emission.segment_seq, 7);
    assert_eq!(emission.kind, EmissionKind::Phrase);
    assert!(emission.is_final, "batch engines emit final");
    assert!(
        emission.words.is_empty(),
        "divergence §6.1: no fabricated timings"
    );
    assert_eq!(
        emission.emission_seq, -1,
        "the session assigns ordering (R-U1)"
    );
    assert_eq!(emission.replaces_seq, -1);

    let calls = asr.transcribe_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].model_path,
        tree.path().join("whisper-base").join("ggml-base.bin")
    );
    assert_eq!(
        calls[0].samples,
        expected_samples(),
        "the s16le fixture reaches the seam decoded (hand-computed expectation)"
    );
    assert_eq!(pcm16_to_samples(&sample_pcm()), expected_samples());
    assert_eq!(
        gateway.total_calls(),
        0,
        "cleanup `off` never leaves the process"
    );
}

/// §5(f): an EMPTY/whitespace transcript short-circuits BEFORE stage 2 — no
/// emission and ZERO gateway traffic, even under a mode that WOULD call
/// stage 2 (so the saving is not an artefact of `cleanup="off"`).
#[test]
fn empty_raw_short_circuits_before_stage2_without_any_gateway_call() {
    let tree = TempTree::new("empty-raw");
    let asr = FakeAsr::default().with_transcribes(vec![Ok("   \n\t ".to_owned())]);
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_eq!(outcome, Ok(Vec::new()), "blank stage-1 text emits nothing");
    assert_eq!(
        gateway.total_calls(),
        0,
        "a pointless billable call never runs (H6)"
    );
    assert_eq!(asr.transcribe_count(), 1);
}

/// §5(g): `cleanup="off"` emits the TRIMMED raw text and never reaches the
/// stage-2 closure (an unscripted gateway call would panic).
#[test]
fn cleanup_off_emits_trimmed_raw_without_invoking_stage2() {
    let tree = TempTree::new("cleanup-off");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default();
    let mut engine = started(&asr, &gateway, tree.path());

    let outcome = engine.process(&segment(3));

    let emissions = outcome.expect("`off` hands back the stage-1 product");
    assert_eq!(emissions.len(), 1);
    assert_eq!(emissions[0].text, TRIMMED_RAW);
    assert_eq!(
        gateway.total_calls(),
        0,
        "stage 2 must never be invoked for `off`"
    );
}

// ============================================================================
// NV-RS10-01 — a stage-2 FAILURE never returns raw text as Ok (§5(h))
// ============================================================================

/// §5(h)/1: HTTP 500 from the cleanup provider.
#[test]
fn cloud_stage2_http_rejection_never_returns_raw_text_as_ok() {
    let tree = TempTree::new("cloud-500");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_chat(vec![http_reject(500)]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_err_is(
        &outcome,
        &LocalError::Transport(AttemptFailure::Definitive(ProviderReject::HttpStatus(500))),
        "HTTP 500 on cloud cleanup",
    );
    assert_eq!(
        gateway.chat_calls().len(),
        1,
        "one billable POST per segment, never replayed (H6)"
    );
}

/// §5(h)/2: transport failure (timeout) on the cleanup provider.
#[test]
fn cloud_stage2_transport_failure_never_returns_raw_text_as_ok() {
    let tree = TempTree::new("cloud-timeout");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_chat(vec![transport_timeout()]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    config
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_err_is(
        &outcome,
        &LocalError::Transport(AttemptFailure::Transport(ProviderReject::Timeout)),
        "timeout on cloud cleanup",
    );
    assert_eq!(gateway.chat_calls().len(), 1, "no automatic retry (H6)");
}

/// §5(h)/3: a MALFORMED stage-2 body is an error, never a raw fallback.
#[test]
fn cloud_stage2_malformed_body_never_returns_raw_text_as_ok() {
    let tree = TempTree::new("cloud-malformed");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_chat(vec![Ok(shapeless_completion())]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_err_is(
        &outcome,
        &LocalError::UnexpectedResponse,
        "malformed stage-2 body",
    );
    assert_eq!(gateway.chat_calls().len(), 1);
}

/// §5(h)/4: a BLANK stage-2 body is `UnexpectedResponse` — a blank cleaned
/// answer is never a licence to rescue the raw text. (A blank `cleaned`
/// string is otherwise unreachable: `completion_text` rejects blank content
/// on BOTH stage-2 routes and `cleanup="off"` cannot produce one after the
/// raw short-circuit — see the report's coverage note.)
#[test]
fn cloud_stage2_blank_body_never_returns_raw_text_as_ok() {
    let tree = TempTree::new("cloud-blank");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_chat(vec![Ok(blank_completion())]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_err_is(
        &outcome,
        &LocalError::UnexpectedResponse,
        "blank stage-2 body",
    );
    assert_eq!(gateway.chat_calls().len(), 1);
}

/// Positive control for the vectors above: when stage 2 SUCCEEDS its text —
/// and only its text — is emitted, so the Err vectors are not passing
/// because stage 2 never ran.
#[test]
fn cloud_stage2_success_emits_the_cleaned_text_and_never_the_raw_one() {
    let tree = TempTree::new("cloud-ok");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_chat(vec![Ok(completion_value(CLEANED_TEXT))]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    config.target_language = "ar".to_owned();
    config
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    let emissions = outcome.expect("a successful stage 2 emits");
    assert_eq!(emissions.len(), 1);
    assert_eq!(emissions[0].text, CLEANED_TEXT);
    assert_ne!(emissions[0].text, TRIMMED_RAW);

    let calls = gateway.chat_calls();
    assert_eq!(calls.len(), 1, "exactly ONE billable call per segment (H6)");
    assert!(
        calls[0].key_present,
        "the cloud route carries the session key"
    );
    assert_eq!(
        calls[0].base_url, "https://api.openai.com/v1",
        "stage 2 uses the configured provider base"
    );
    assert_eq!(
        calls[0].payload.get("model").and_then(Value::as_str),
        Some("gpt-4o-mini"),
        "post_model is the stage-2 model"
    );
}

// ============================================================================
// local-ollama route — §5(i)
// ============================================================================

/// §5(i)/1: an unreachable local endpoint fails as `PresenceUnreachable`
/// with NO POST and NO cloud fallback (D6).
#[test]
fn local_ollama_probe_failure_is_presence_unreachable_without_any_post() {
    let tree = TempTree::new("ollama-down");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_probes(vec![Err(wl_app::PresenceError)]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "local-ollama".to_owned();
    config.cleanup_model = "qwen2.5:7b".to_owned();
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_err_is(
        &outcome,
        &LocalError::PresenceUnreachable,
        "Ollama probe failed",
    );
    assert_eq!(gateway.probe_calls().len(), 1);
    assert_eq!(
        gateway.chat_calls().len(),
        0,
        "a failed presence probe never POSTs and never falls back to cloud"
    );
}

/// §5(i)/2: probe OK → ONE keyless POST to `OLLAMA_BASE_URL` using
/// `cleanup_model` when set, otherwise `post_model`.
#[test]
fn local_ollama_posts_keylessly_with_cleanup_model_then_post_model() {
    let tree = TempTree::new("ollama-up");
    // First segment: `cleanup_model` wins. Second: it is empty, so
    // `post_model` is inherited.
    let asr =
        FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned()), Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default()
        .with_probes(vec![Ok(()), Ok(())])
        .with_chat(vec![
            Ok(completion_value(CLEANED_TEXT)),
            Ok(completion_value(CLEANED_TEXT)),
        ]);
    let mut config = local_config(tree.path());
    config.cleanup_mode = "local-ollama".to_owned();
    config.cleanup_model = "qwen2.5:7b".to_owned();
    {
        let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
        materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
        engine.start(config).expect("arming must succeed");

        let first = engine.process(&segment(1)).expect("stage 2 succeeded");
        assert_eq!(first[0].text, CLEANED_TEXT);
    }

    // A FRESH session (a second `start` on an armed engine is ignored, so
    // inheritance is proven with a newly armed engine — §5(c)).
    let mut without_cleanup_model = local_config(tree.path());
    without_cleanup_model.cleanup_mode = "local-ollama".to_owned();
    without_cleanup_model.cleanup_model = String::new();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    engine
        .start(without_cleanup_model)
        .expect("arming must succeed");

    let second = engine.process(&segment(2)).expect("stage 2 succeeded");
    assert_eq!(second[0].text, CLEANED_TEXT);

    let probes = gateway.probe_calls();
    assert_eq!(probes.len(), 2, "ONE bounded presence probe per segment");
    assert_eq!(probes[0].base_url, OLLAMA_BASE_URL);

    let calls = gateway.chat_calls();
    assert_eq!(calls.len(), 2, "at most one billable POST per segment (H6)");
    assert!(
        !calls[0].key_present,
        "the local route is keyless (never a cloud credential)"
    );
    assert_eq!(calls[0].base_url, OLLAMA_BASE_URL);
    assert_eq!(
        calls[0].payload.get("model").and_then(Value::as_str),
        Some("qwen2.5:7b"),
        "cleanup_model wins when set"
    );
    assert_eq!(
        calls[1].payload.get("model").and_then(Value::as_str),
        Some("gpt-4o-mini"),
        "an empty cleanup_model inherits post_model"
    );
}

/// §5(i)/3: probe OK but NO usable model → `MissingModel` BEFORE the POST.
#[test]
fn local_ollama_without_any_model_is_missing_model_before_the_post() {
    let tree = TempTree::new("ollama-no-model");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_probes(vec![Ok(())]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "local-ollama".to_owned();
    config.cleanup_model = String::new();
    config.post_model = String::new();
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_err_is(&outcome, &LocalError::MissingModel, "no cleanup model");
    assert_eq!(gateway.probe_calls().len(), 1, "the probe ran first");
    assert_eq!(gateway.chat_calls().len(), 0, "no POST without a model");
}

// ============================================================================
// fail-closed gates — §5(j), §5(l)
// ============================================================================

/// §5(j): an unknown cleanup mode fails CLOSED with `UnknownCleanupMode`
/// and dispatches NOTHING (no probe, no POST, no cloud fallback).
#[test]
fn unknown_cleanup_mode_fails_closed_without_any_gateway_call() {
    let tree = TempTree::new("unknown-mode");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "banana".to_owned();
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    match &outcome {
        Ok(_) => panic!("an unknown cleanup mode must never emit (fail closed)"),
        Err(LocalError::UnknownCleanupMode(reason)) => assert_eq!(reason.mode(), "banana"),
        Err(other) => panic!("unexpected verdict: {other:?}"),
    }
    assert_eq!(
        asr.transcribe_count(),
        1,
        "stage 1 runs first (Python order)"
    );
    assert_eq!(
        gateway.total_calls(),
        0,
        "zero gateway traffic for an unknown mode"
    );
}

/// §5(l) F-2: a Gemini-bound `cloud` route without consent is rejected
/// BEFORE ASR — the recorder stays EMPTY, so neither audio nor text ever
/// reaches a provider.
#[test]
fn gemini_bound_cloud_cleanup_without_consent_never_reaches_asr() {
    let tree = TempTree::new("gemini-consent");
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta".to_owned();
    config.gemini_enabled = false;
    engine.start(config).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    assert_err_is(&outcome, &LocalError::ConsentRequired, "F-2 consent gate");
    assert_eq!(
        asr.transcribe_count(),
        0,
        "a refused gate fires BEFORE the ASR seam"
    );
    assert_eq!(
        gateway.total_calls(),
        0,
        "a refused gate dispatches nothing"
    );
}

// ============================================================================
// RTF honesty — §5(m)
// ============================================================================

/// §5(m): `estimated_rtf` is `None` until a decode completes, then the mean
/// of the LAST `RTF_WINDOW = 8` samples only (a zero-audio segment records
/// nothing), so the value can never be fabricated or unbounded.
#[test]
fn rtf_is_none_until_a_decode_completes_and_the_window_stays_bounded_at_eight() {
    let tree = TempTree::new("rtf");
    let transcript = RAW_TEXT.to_owned();
    let asr = FakeAsr::default().with_transcribes(vec![Ok(transcript); 18]);
    let gateway = FakeGateway::default();
    let mut engine = started(&asr, &gateway, tree.path());

    // Never fabricated: no decode has completed yet.
    assert_eq!(engine.estimated_rtf(), None);

    // A zero-audio segment records NOTHING (never an infinite RTF).
    engine
        .process(&silent_segment(1))
        .expect("cleanup `off` emits");
    assert_eq!(engine.estimated_rtf(), None, "zero-audio records no sample");

    // Eight TINY-audio segments fill the window with HUGE ratios.
    for seq in 2..=9 {
        let mut unit = segment(seq);
        unit.audio_seconds = TINY_AUDIO;
        engine.process(&unit).expect("cleanup `off` emits");
    }
    let filled = engine.estimated_rtf().expect("eight samples recorded");
    assert!(
        filled > 1e100,
        "a tiny-audio decode measures a huge ratio: {filled}"
    );

    // Eight HUGE-audio segments push every huge ratio OUT: if the window
    // were unbounded the mean would stay ~1e296.
    for seq in 10..=17 {
        let mut unit = segment(seq);
        unit.audio_seconds = HUGE_AUDIO;
        engine.process(&unit).expect("cleanup `off` emits");
    }
    let bounded = engine.estimated_rtf().expect("still eight samples");
    assert!(
        bounded < 1e100,
        "RTF_WINDOW must evict the oldest samples (bounded deque): mean={bounded}"
    );
    assert!(
        bounded > 0.0,
        "a completed decode always records a real number"
    );

    // A zero-audio segment records NOTHING: the mean stays BIT-IDENTICAL.
    engine
        .process(&silent_segment(18))
        .expect("cleanup `off` emits");
    assert_eq!(
        engine.estimated_rtf(),
        Some(bounded),
        "zero-audio segments must not shift the window"
    );
}

// ============================================================================
// §5(o) — the AsrFailure → LocalError mapping table
// ============================================================================

/// §5(o): all three ASR failures map onto their own class (and a process-time
/// missing model keeps the resolved tier id).
#[test]
fn asr_failure_maps_three_ways_onto_the_local_taxonomy() {
    assert_eq!(
        LocalError::from_asr(AsrFailure::ModelMissing, "whisper-small"),
        LocalError::ModelNotDownloaded {
            model_id: "whisper-small".to_owned()
        }
    );
    assert_eq!(
        LocalError::from_asr(AsrFailure::BadSampleRate, "whisper-base"),
        LocalError::BadSampleRate
    );
    assert_eq!(
        LocalError::from_asr(AsrFailure::BackendUnavailable, "whisper-base"),
        LocalError::BackendUnavailable
    );
}

/// The process-time verdict is reachable end-to-end: a model file that
/// passed `start` but is rejected by the seam surfaces as
/// `ModelNotDownloaded` with the tier id, never as a panic or raw text.
#[test]
fn a_process_time_asr_failure_surfaces_as_its_own_class() {
    let tree = TempTree::new("asr-model-missing");
    let asr = FakeAsr::default().with_transcribes(vec![Err(AsrFailure::ModelMissing)]);
    let gateway = FakeGateway::default();
    let mut engine = started(&asr, &gateway, tree.path());

    let outcome = engine.process(&segment(1));
    assert_eq!(
        outcome,
        Err(LocalError::ModelNotDownloaded {
            model_id: "whisper-base".to_owned()
        })
    );
    assert_eq!(gateway.total_calls(), 0, "no stage 2 without a transcript");

    let asr_failure =
        FakeAsr::default().with_transcribes(vec![Err(AsrFailure::BackendUnavailable)]);
    let gateway2 = FakeGateway::default();
    let mut second = started(&asr_failure, &gateway2, tree.path());
    assert_eq!(
        second.process(&segment(1)),
        Err(LocalError::BackendUnavailable)
    );
}

// ============================================================================
// §5(p) — D11: no transcript and no key in ANY rendered string
// ============================================================================

/// §5(p): a scripted transcript and a sentinel key must never appear in any
/// `Display`/`Debug` rendering of the errors or the config.
#[test]
fn transcript_and_key_material_never_appear_in_any_rendered_error_or_config() {
    let tree = TempTree::new("d11");
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    config
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());

    let rendered_config = format!("{config:?}");
    assert!(
        !rendered_config.contains(SENTINEL_KEY),
        "D11: the key map must be redacted in Debug"
    );
    assert!(
        rendered_config.contains("<redacted>"),
        "the manual Debug must say <redacted>"
    );

    // Every reachable error class, rendered BOTH ways.
    let errors = [
        LocalError::NotStarted,
        LocalError::BackendUnavailable,
        LocalError::ModelNotDownloaded {
            model_id: "whisper-base".to_owned(),
        },
        LocalError::BadSampleRate,
        LocalError::UnknownCleanupMode(wl_domain::UnknownCleanupMode::new("banana")),
        LocalError::ConsentRequired,
        LocalError::PresenceUnreachable,
        LocalError::MissingModel,
        LocalError::Transport(AttemptFailure::Definitive(ProviderReject::HttpStatus(500))),
        LocalError::Transport(AttemptFailure::Transport(ProviderReject::Timeout)),
        LocalError::QuotaExhausted {
            reset_at: 1_700_000_000,
        },
        LocalError::UnexpectedResponse,
    ];
    for error in errors {
        let display = format!("{error}");
        let debug = format!("{error:?}");
        for rendered in [&display, &debug] {
            assert!(
                !rendered.contains(SENTINEL_KEY),
                "D11: a key leaked into {rendered:?}"
            );
            assert!(
                !rendered.contains(TRIMMED_RAW),
                "D11: a transcript leaked into {rendered:?}"
            );
        }
    }

    // And the LIVE path: a real stage-2 failure while a transcript and a key
    // are both in flight.
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default().with_chat(vec![transport_timeout()]);
    let mut engine = LocalEngine::new(&asr, &gateway, open_gate());
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
    let mut live = local_config(tree.path());
    live.cleanup_mode = "cloud".to_owned();
    live.api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    engine.start(live).expect("arming must succeed");

    let outcome = engine.process(&segment(1));
    let error = outcome.expect_err("a stage-2 failure must be an Err (NV-RS10-01)");
    let rendered = format!("{error} | {error:?}");
    assert!(
        !rendered.contains(SENTINEL_KEY),
        "D11: the live error leaked the key: {rendered}"
    );
    assert!(
        !rendered.contains(TRIMMED_RAW),
        "D11: the live error leaked the transcript: {rendered}"
    );
}

// ============================================================================
// D6 quota admission (A6 §5 / proposal a6-quota-wire) — a refusal runs BEFORE
// consent and BEFORE the ASR seam with ZERO calls; consent KEEPS the reserve.
// ============================================================================

#[test]
fn exhausted_quota_returns_quota_exhausted_with_zero_asr_and_zero_gateway_calls() {
    let tree = TempTree::new("quota-exhausted");
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");

    // `local.day = 1` against a 2-second unit (ceil → 2 units): the
    // ADMISSION check refuses (`0 + 2 > 1`) even though the local
    // skip-charge rule (N-W3) never accrues `used` — admission, not usage,
    // is what gates the dispatch. Both doubles are UNSCRIPTED: a single
    // decode or provider byte panics inside them.
    let gate = gate_for(ENGINE_ID, limit_overrides("local.day", 1));
    let asr = FakeAsr::default();
    let gateway = FakeGateway::default();
    let mut engine = LocalEngine::new(&asr, &gateway, gate.clone());

    // The config is ALSO consent-refused (Gemini-bound cloud cleanup without
    // consent): D6 order pins the quota refusal FIRST (N-W1 — Python charges
    // in the session before `engine.process` runs consent), and the verdict
    // carries only `reset_at` — no alternate engine (A3 R1).
    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta".to_owned();
    config.gemini_enabled = false;
    engine.start(config).expect("arming must succeed");

    let mut unit = segment(1);
    unit.audio_seconds = 2.0;
    assert_eq!(
        engine.process(&unit),
        Err(LocalError::QuotaExhausted { reset_at: 0 }),
        "the blocking window's raw reset_at is 0 — an honest unknown-reset blank"
    );
    assert_eq!(
        asr.transcribe_count(),
        0,
        "ZERO ASR calls: `transcribe_pcm16` never runs on a refusal"
    );
    assert_eq!(
        gateway.total_calls(),
        0,
        "ZERO gateway calls: no chat, no probe on a refusal"
    );
    assert_eq!(
        window_used(&gate, ENGINE_ID, WINDOW_DAY),
        0,
        "N-W3: local never accrues `used` — and a refusal charges nothing"
    );

    // The refusal is TERMINAL for the segment: it repeats verbatim instead
    // of degrading into a consent verdict, a decode, or a fallback.
    let mut retry = segment(2);
    retry.audio_seconds = 2.0;
    assert_eq!(
        engine.process(&retry),
        Err(LocalError::QuotaExhausted { reset_at: 0 })
    );
    assert_eq!(
        asr.transcribe_count(),
        0,
        "still zero ASR calls on the retry"
    );
    assert_eq!(gateway.total_calls(), 0, "still zero gateway calls");
}

#[test]
fn consent_refusal_after_reserve_keeps_the_charge() {
    let tree = TempTree::new("quota-consent-charge");
    materialise_model(tree.path(), "whisper-base", "ggml-base.bin");

    // ORDER/WIRING probe: the reserve pair runs BEFORE the consent gate and
    // has NO refund path (A6 s6.2-4 — Python keeps a pre-dispatch
    // reservation). The local skip-charge rule (N-W3) makes a real `local`
    // gate UNOBSERVABLE here (`used` never moves), so a CHARGEABLE session
    // gate id proves the wiring directly: charge FIRST, consent SECOND, the
    // refusal refunds NOTHING, and no dispatch happens.
    let gate = gate_for("openai", limit_overrides("openai.day", 10));
    let asr = FakeAsr::default();
    let gateway = FakeGateway::default(); // UNSCRIPTED: any call panics
    let mut engine = LocalEngine::new(&asr, &gateway, gate.clone());

    let mut config = local_config(tree.path());
    config.cleanup_mode = "cloud".to_owned();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta".to_owned();
    config.gemini_enabled = false;
    engine.start(config.clone()).expect("arming must succeed");

    assert_eq!(
        engine.process(&segment(1)),
        Err(LocalError::ConsentRequired)
    );
    assert_eq!(
        asr.transcribe_count(),
        0,
        "consent refuses BEFORE the ASR seam"
    );
    assert_eq!(gateway.total_calls(), 0, "and before any gateway byte");
    assert_eq!(
        window_used(&gate, "openai", WINDOW_DAY),
        1,
        "the pre-consent reservation is KEPT — a consent refusal never refunds it"
    );

    // The kept charge is REAL budget: a second refusal charges AGAIN
    // (used = 2) instead of silently re-admitting for free.
    assert_eq!(
        engine.process(&segment(2)),
        Err(LocalError::ConsentRequired)
    );
    assert_eq!(window_used(&gate, "openai", WINDOW_DAY), 2);
    assert_eq!(asr.transcribe_count(), 0, "still ZERO ASR calls");
    assert_eq!(gateway.total_calls(), 0, "still ZERO gateway calls");

    // N-W3 COMPANION: with the session's REAL `local` gate the same consent
    // refusal leaves `used` at 0 — local NEVER accrues, exactly like Python's
    // `_charge` skip rule, while still reserving before consent.
    let local_gate = gate_for(ENGINE_ID, limit_overrides("local.day", 10));
    let local_asr = FakeAsr::default();
    let local_gateway = FakeGateway::default();
    let mut local_engine = LocalEngine::new(&local_asr, &local_gateway, local_gate.clone());
    local_engine.start(config).expect("arming must succeed");

    assert_eq!(
        local_engine.process(&segment(3)),
        Err(LocalError::ConsentRequired)
    );
    assert_eq!(local_asr.transcribe_count(), 0, "ZERO ASR calls");
    assert_eq!(local_gateway.total_calls(), 0, "ZERO gateway calls");
    assert_eq!(
        window_used(&local_gate, ENGINE_ID, WINDOW_DAY),
        0,
        "N-W3: a `local` gate never accrues `used` (Python `_charge` skip rule)"
    );
}

// ============================================================================
// Phase 23-Quality — VerifiedModelStorePort integration inside LocalEngine
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocateGgmlCall {
    store_dir: PathBuf,
    model_id: String,
    artifact_count: usize,
}

#[derive(Default)]
struct FakeVerifiedModelStore {
    locate_calls: Mutex<Vec<LocateGgmlCall>>,
    locate_script: Mutex<VecDeque<Result<PathBuf, ModelVerifyError>>>,
}

impl FakeVerifiedModelStore {
    fn with_locate_results(self, results: Vec<Result<PathBuf, ModelVerifyError>>) -> Self {
        *lock(&self.locate_script) = results.into();
        self
    }

    fn locate_calls(&self) -> Vec<LocateGgmlCall> {
        lock(&self.locate_calls).clone()
    }
}

impl VerifiedModelStorePort for FakeVerifiedModelStore {
    fn verify_file(
        &self,
        _path: &Path,
        _expected_sha256: &str,
        _expected_size: u64,
    ) -> Result<(), ModelVerifyError> {
        panic!("LocalEngine::start must delegate via locate_verified_ggml, not verify_file")
    }

    fn locate_verified_ggml(
        &self,
        store_dir: &Path,
        manifest: &ModelManifest,
        model_id: &str,
    ) -> Result<PathBuf, ModelVerifyError> {
        lock(&self.locate_calls).push(LocateGgmlCall {
            store_dir: store_dir.to_path_buf(),
            model_id: model_id.to_owned(),
            artifact_count: manifest.artifacts.len(),
        });
        lock(&self.locate_script)
            .pop_front()
            .expect("UNSCRIPTED locate_verified_ggml")
    }

    fn locate_verified_silero(
        &self,
        _store_dir: &Path,
        _manifest: &ModelManifest,
    ) -> Result<PathBuf, ModelVerifyError> {
        panic!("LocalEngine::start must not call locate_verified_silero")
    }
}

#[test]
fn with_verified_store_arms_verified_ggml_path_and_emits_phrase_on_process() {
    let tree = TempTree::new("verified-store-ok");
    let verified_path = tree
        .path()
        .join("verified-slot")
        .join("1")
        .join("ggml-base.bin");
    fs::create_dir_all(verified_path.parent().expect("parent")).expect("create fixture dir");
    fs::write(&verified_path, b"QA-VERIFIED-GGML").expect("write fixture");

    let manifest = rust_default_manifest();
    let expected_artifacts = manifest.artifacts.len();
    let store =
        FakeVerifiedModelStore::default().with_locate_results(vec![Ok(verified_path.clone())]);
    let asr = FakeAsr::default().with_transcribes(vec![Ok(RAW_TEXT.to_owned())]);
    let gateway = FakeGateway::default();
    let mut engine =
        LocalEngine::with_verified_store(&asr, &gateway, open_gate(), &store, manifest);

    assert_eq!(engine.start(local_config(tree.path())), Ok(()));
    assert_eq!(engine.model_id(), "whisper-base");
    assert_eq!(asr.transcribe_count(), 0, "start must never decode");
    assert_eq!(
        store.locate_calls(),
        vec![LocateGgmlCall {
            store_dir: tree.path().to_path_buf(),
            model_id: "whisper-base".to_owned(),
            artifact_count: expected_artifacts,
        }]
    );

    let emissions = engine
        .process(&segment(11))
        .expect("verified store path must decode and emit Phrase");
    assert_eq!(emissions.len(), 1);
    assert_eq!(emissions[0].kind, EmissionKind::Phrase);
    assert!(emissions[0].is_final);
    assert_eq!(emissions[0].text, TRIMMED_RAW);
    assert_eq!(emissions[0].segment_seq, 11);
    assert!(emissions[0].words.is_empty());

    let calls = asr.transcribe_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model_path, verified_path);
    assert_eq!(calls[0].samples, expected_samples());
    assert_eq!(gateway.total_calls(), 0);
}

#[test]
fn with_verified_store_fails_closed_on_verification_errors_without_decoding() {
    for verify_err in [
        ModelVerifyError::DigestMismatch,
        ModelVerifyError::SizeMismatch,
        ModelVerifyError::UnsupportedFormat,
        ModelVerifyError::NotFound,
    ] {
        let tree = TempTree::new("verified-store-fail");
        // Place an unverified file at the flat path to prove `with_verified_store`
        // never bypasses or falls back to unverified discovery on failure.
        materialise_model(tree.path(), "whisper-base", "ggml-base.bin");
        let before = list_tree(tree.path());

        let store = FakeVerifiedModelStore::default().with_locate_results(vec![Err(verify_err)]);
        let asr = FakeAsr::default();
        let gateway = FakeGateway::default();
        let mut engine = LocalEngine::with_verified_store(
            &asr,
            &gateway,
            open_gate(),
            &store,
            rust_default_manifest(),
        );

        let start_outcome = engine.start(local_config(tree.path()));
        assert_eq!(
            start_outcome,
            Err(LocalError::ModelNotDownloaded {
                model_id: "whisper-base".to_owned(),
            }),
            "verification error {verify_err:?} must fail closed as ModelNotDownloaded"
        );
        assert_eq!(engine.model_id(), "");
        assert_eq!(
            engine.process(&segment(1)),
            Err(LocalError::NotStarted),
            "engine must remain NotStarted after {verify_err:?}"
        );
        assert_eq!(
            asr.transcribe_count(),
            0,
            "transcribe_pcm16 call count must remain 0 on {verify_err:?}"
        );
        assert_eq!(gateway.total_calls(), 0);
        assert_eq!(store.locate_calls().len(), 1);
        assert_eq!(list_tree(tree.path()), before);
    }
}
