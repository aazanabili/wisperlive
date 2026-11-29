//! A6 §6 — `ChunkedEngine` headless contract suite (Tier 3, QA-owned).
//!
//! QA-owned test-only file: it edits no production source, no governance, no
//! dependency manifest, and it performs NO network I/O — every provider
//! exchange is served by the scripted [`FakeGateway`] below, so no live
//! provider is ever contacted (no DNS, no socket, no key).
//!
//! The headline invariant is NV-RS10-01: a stage-2 (cleanup) FAILURE must
//! propagate as `Err` and raw stage-1 text must NEVER surface as `Ok`. The
//! vectors below prove that through `cloud`, `local-ollama`, a malformed
//! stage-2 body, a blank stage-2 body, and a transport failure — plus the
//! fail-closed gates around it (missing groq credential, unknown cleanup
//! mode, F-2 consent — including the consent-FIRST vectors proving a refused
//! gate records ZERO gateway calls — H1 size gate, presence probe), plus the
//! D6 quota vectors (an exhausted session gate refuses with `QuotaExhausted`
//! and ZERO gateway/ASR calls; a consent refusal KEEPS the pre-dispatch
//! reservation).

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use wl_app::usecases::chunked_engine::OLLAMA_BASE_URL;
use wl_app::usecases::quota_gate::{QuotaGate, SharedQuotaGate};
use wl_app::{
    ChunkedEngine, ChunkedEngineConfig, ChunkedError, PresenceError, ProviderGatewayPort,
};
use wl_domain::dictation::{EmissionKind, SegmentIn, WordSpan};
use wl_domain::gemini_gate::CONSENT_MESSAGE;
use wl_domain::groq_wire::GROQ_DEFAULT_MODEL;
use wl_domain::pcm::{pcm16_to_wav_bytes, PCM_SAMPLE_RATE_HZ};
use wl_domain::quota::WINDOW_DAY;
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::wire;
use wl_domain::{base64_encode, providers, Map, Value};

/// TEST SENTINEL — never a live credential; used to prove key material can
/// never be observed in any rendered string (D11/§5.6).
const SENTINEL_KEY: &str = "sk-qa-sentinel-9f3c1a7e";

/// Synthetic transcript — never real user speech.
const RAW_TEXT: &str = "  مرحبا بالعالم  ";

/// What stage 1 actually yields: `completion_text` TRIMS, and that trimmed
/// string is what stage 2 receives.
const TRIMMED_RAW: &str = "مرحبا بالعالم";

/// 64 bytes of synthetic s16le PCM (32 samples) — even-length, as every real
/// recorder buffer is.
fn sample_pcm() -> Vec<u8> {
    (0u8..64).collect()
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

// --- the scripted outbound double -------------------------------------------

/// One recorded `chat_completion` dispatch.
#[derive(Debug, Clone, PartialEq)]
struct ChatCall {
    base_url: String,
    key_present: bool,
    payload: Value,
}

/// One recorded `transcribe_multipart` dispatch (the file part is owned).
#[derive(Debug, Clone, PartialEq)]
struct MultipartCall {
    base_url: String,
    key_present: bool,
    fields: Vec<(String, String)>,
    file_field: String,
    file_name: String,
    file_type: String,
    file_bytes: Vec<u8>,
}

/// One recorded `probe_presence` dispatch.
#[derive(Debug, Clone, PartialEq)]
struct ProbeCall {
    base_url: String,
    timeout: Duration,
}

/// `ProviderGatewayPort` double: records every call and replays a scripted
/// result. An UNSCRIPTED call panics immediately, which is how "this stage
/// must not run at all" is enforced from outside the engine.
#[derive(Default)]
struct FakeGateway {
    chat: Mutex<Vec<ChatCall>>,
    multipart: Mutex<Vec<MultipartCall>>,
    probes: Mutex<Vec<ProbeCall>>,
    chat_script: Mutex<VecDeque<Result<Value, AttemptFailure<ProviderReject>>>>,
    multipart_script: Mutex<VecDeque<Result<Value, AttemptFailure<ProviderReject>>>>,
    probe_script: Mutex<VecDeque<Result<(), PresenceError>>>,
}

/// Lock helper that survives a poisoned mutex (the panicking assertion inside
/// a call has already failed the test — the recorded evidence stays readable).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FakeGateway {
    fn with_chat(self, results: Vec<Result<Value, AttemptFailure<ProviderReject>>>) -> Self {
        *lock(&self.chat_script) = results.into();
        self
    }

    fn with_multipart(self, results: Vec<Result<Value, AttemptFailure<ProviderReject>>>) -> Self {
        *lock(&self.multipart_script) = results.into();
        self
    }

    fn with_probe(self, results: Vec<Result<(), PresenceError>>) -> Self {
        *lock(&self.probe_script) = results.into();
        self
    }

    fn chat_calls(&self) -> Vec<ChatCall> {
        lock(&self.chat).clone()
    }

    fn multipart_calls(&self) -> Vec<MultipartCall> {
        lock(&self.multipart).clone()
    }

    fn probe_calls(&self) -> Vec<ProbeCall> {
        lock(&self.probes).clone()
    }

    fn total_calls(&self) -> usize {
        lock(&self.chat).len() + lock(&self.multipart).len() + lock(&self.probes).len()
    }
}

impl ProviderGatewayPort for FakeGateway {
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
        let scripted = lock(&self.chat_script).pop_front();
        scripted.unwrap_or_else(|| {
            panic!("UNSCRIPTED chat_completion #{attempt} to {base_url} — a stage this test forbids ran")
        })
    }

    fn transcribe_multipart(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        fields: &[(&str, &str)],
        file_part: (&str, &str, &str, &[u8]),
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        let mut calls = lock(&self.multipart);
        calls.push(MultipartCall {
            base_url: base_url.to_owned(),
            key_present: api_key.is_some_and(|key| !key.is_empty()),
            fields: fields
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            file_field: file_part.0.to_owned(),
            file_name: file_part.1.to_owned(),
            file_type: file_part.2.to_owned(),
            file_bytes: file_part.3.to_vec(),
        });
        let attempt = calls.len();
        drop(calls);
        let scripted = lock(&self.multipart_script).pop_front();
        scripted.unwrap_or_else(|| {
            panic!("UNSCRIPTED transcribe_multipart #{attempt} to {base_url} — a stage this test forbids ran")
        })
    }

    fn probe_presence(&self, base_url: &str, timeout: Duration) -> Result<(), PresenceError> {
        let mut calls = lock(&self.probes);
        calls.push(ProbeCall {
            base_url: base_url.to_owned(),
            timeout,
        });
        let attempt = calls.len();
        drop(calls);
        let scripted = lock(&self.probe_script).pop_front();
        scripted.unwrap_or_else(|| {
            panic!("UNSCRIPTED probe_presence #{attempt} to {base_url} — a stage this test forbids ran")
        })
    }
}

// --- response / verdict builders --------------------------------------------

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

/// A body `completion_text` must reject as `Unexpected` (no usable content).
fn shapeless_completion() -> Value {
    let mut root = Map::new();
    root.insert("choices".to_owned(), Value::Array(Vec::new()));
    Value::Object(root)
}

/// A body whose content is blank — `completion_text` reports `Empty`.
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

/// A well-formed `verbose_json` transcription body.
fn verbose_value(text: &str, words: Vec<Value>) -> Value {
    let mut root = Map::new();
    root.insert("text".to_owned(), Value::String(text.to_owned()));
    root.insert("words".to_owned(), Value::Array(words));
    Value::Object(root)
}

/// One `words[]` entry with vendor SECONDS.
fn word_value(start: f64, end: f64, token: &str) -> Value {
    let mut entry = Map::new();
    entry.insert("word".to_owned(), Value::String(token.to_owned()));
    entry.insert("start".to_owned(), Value::from(start));
    entry.insert("end".to_owned(), Value::from(end));
    Value::Object(entry)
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

// --- configuration builders --------------------------------------------------

/// A baseline chat-path config: non-groq engine, cleanup `off`.
fn chat_config() -> ChunkedEngineConfig {
    ChunkedEngineConfig {
        chunked_engine: "openai".to_owned(),
        chunked_asr_model: String::new(),
        provider_id: "openai".to_owned(),
        provider_base_url: "https://api.openai.com/v1".to_owned(),
        dialect: "openai".to_owned(),
        transcription_model: "whisper-1".to_owned(),
        post_model: "gpt-4o-mini".to_owned(),
        cleanup_mode: "off".to_owned(),
        cleanup_model: String::new(),
        target_language: String::new(),
        gemini_enabled: false,
        api_keys: BTreeMap::new(),
    }
}

/// A baseline groq-whisper config WITH the credential the preflight demands.
fn groq_config() -> ChunkedEngineConfig {
    let mut config = chat_config();
    config.chunked_engine = "groq-whisper".to_owned();
    config.provider_id = "groq".to_owned();
    // Deliberately NOT the Groq registry URL: the engine must ignore the
    // chat provider's base and use the registry ASR endpoint instead.
    config.provider_base_url = "https://chat-lookalike.invalid/v1".to_owned();
    config
        .api_keys
        .insert("groq".to_owned(), SENTINEL_KEY.to_owned());
    config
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

/// The CONSTRUCTOR-RIPPLE baseline gate (proposal a6-quota-wire §7.7): EMPTY
/// overrides leave every window at `-1` (unknown budget → `check_admission`
/// admits for ANY engine id and ANY unit count), so every pre-existing
/// vector's expectation is unchanged. The gate's engine id is SESSION-owned
/// and never read by the engine under test — the id/unit/limit-sensitive
/// vectors below build their own explicit gates.
fn open_gate() -> SharedQuotaGate {
    gate_for("session", Map::new())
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

// ============================================================================
// start() — fail-closed credential preflight (U4/D6)
// ============================================================================

#[test]
fn start_groq_without_a_key_fails_closed_and_never_arms_the_engine() {
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    // A key under the WRONG slot must not satisfy the preflight: the engine
    // id "groq-whisper" is never a vendor slot, and "openai" is not "groq".
    let mut wrong_slot = groq_config();
    wrong_slot.api_keys.clear();
    wrong_slot
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    wrong_slot
        .api_keys
        .insert("groq-whisper".to_owned(), SENTINEL_KEY.to_owned());
    assert_eq!(
        engine.start(wrong_slot),
        Err(ChunkedError::MissingCredential),
        "the credential must be read from the `groq` slot only"
    );
    // Arming failed → the engine is still NOT started.
    assert_eq!(engine.process(&segment(1)), Err(ChunkedError::NotStarted));

    // An empty key is falsy in Python and must be rejected here too.
    let mut empty_slot = groq_config();
    empty_slot.api_keys.insert("groq".to_owned(), String::new());
    assert_eq!(
        engine.start(empty_slot),
        Err(ChunkedError::MissingCredential),
        "an empty groq key must fail closed before any state is armed"
    );
    assert_eq!(engine.process(&segment(1)), Err(ChunkedError::NotStarted));

    assert_eq!(
        gateway.total_calls(),
        0,
        "start never contacts the network, and a failed start never reaches a provider"
    );
}

#[test]
fn start_accepts_a_keyless_non_groq_provider_and_a_truthy_whitespace_key() {
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    // Keyless local/keyless presets are legal (D2) — no credential gate.
    engine
        .start(chat_config())
        .expect("a non-groq engine must start without any key");
    engine.close();

    // Python truthiness parity: `"   "` is truthy, so it is ACCEPTED by the
    // preflight (only absent/empty keys are rejected).
    let mut whitespace = groq_config();
    whitespace
        .api_keys
        .insert("groq".to_owned(), "   ".to_owned());
    engine
        .start(whitespace)
        .expect("a non-empty (truthy) groq key passes the preflight, exactly like Python");
    engine.close();

    assert_eq!(gateway.total_calls(), 0, "start is offline by contract");
}

// ============================================================================
// process() — lifecycle
// ============================================================================

#[test]
fn process_is_not_started_before_start_and_after_close() {
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    assert_eq!(engine.process(&segment(1)), Err(ChunkedError::NotStarted));

    let mut config = chat_config();
    config.cleanup_mode = "off".to_owned();
    engine.start(config).expect("baseline start must succeed");
    engine.close();

    assert_eq!(engine.process(&segment(2)), Err(ChunkedError::NotStarted));
    assert_eq!(
        gateway.total_calls(),
        0,
        "an engine that was never started (or was closed) must never dispatch"
    );
}

// ============================================================================
// groq-whisper path
// ============================================================================

#[test]
fn groq_happy_path_sends_the_registry_endpoint_with_v1_fields_and_trimmed_words() {
    let vendor_words = vec![
        word_value(0.2, 0.4, "hello"),
        // midpoint 5.5 s — far outside the unit's speech span (0..1 s).
        word_value(5.0, 6.0, "outside"),
        word_value(0.6, 0.8, "world"),
    ];
    let gateway =
        FakeGateway::default().with_multipart(vec![Ok(verbose_value("  مرحبا  ", vendor_words))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = groq_config();
    config.target_language = "Arabic".to_owned();
    engine
        .start(config)
        .expect("groq start with a key must arm");

    let emissions = engine.process(&segment(7)).expect("groq path must succeed");

    // --- exactly one final phrase, ordering keys untouched ------------------
    assert_eq!(emissions.len(), 1, "one segment → at most one emission");
    let emission = &emissions[0];
    assert_eq!(
        emission.text, "مرحبا",
        "the vendor text is trimmed, never rewritten"
    );
    assert_eq!(emission.segment_seq, 7, "echoes the segment it came from");
    assert_eq!(
        emission.emission_seq, -1,
        "the SESSION assigns ordering, not the engine"
    );
    assert_eq!(emission.replaces_seq, -1, "a fresh phrase replaces nothing");
    assert_eq!(emission.kind, EmissionKind::Phrase);
    assert_eq!(emission.kind.as_str(), "phrase");
    assert!(emission.is_final, "batch engines emit final text");
    let kept: Vec<&str> = emission
        .words
        .iter()
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(
        kept,
        ["hello", "world"],
        "D5 midpoint trim drops the out-of-span word and keeps the rest in order"
    );

    // --- the wire exactly as Python builds it -------------------------------
    let calls = gateway.multipart_calls();
    assert_eq!(calls.len(), 1, "exactly ONE multipart dispatch (H6)");
    let call = &calls[0];
    assert_eq!(
        call.base_url, "https://api.groq.com/openai/v1",
        "the ASR base is ALWAYS the Groq registry URL, never the chat provider base"
    );
    assert_eq!(
        call.base_url,
        providers::get_provider("groq")
            .map(|preset| preset.base_url)
            .expect("the registry owns a `groq` row"),
        "and it is the registry's own value"
    );
    assert!(call.key_present, "the groq key rides the request");
    assert_eq!(
        call.fields,
        [
            ("model".to_owned(), GROQ_DEFAULT_MODEL.to_owned()),
            ("response_format".to_owned(), "verbose_json".to_owned()),
            ("timestamp_granularities[]".to_owned(), "word".to_owned()),
            ("language".to_owned(), "ar".to_owned()),
        ],
        "field order and content are the V1 contract"
    );
    assert_eq!(call.file_field, "file");
    assert_eq!(call.file_name, "segment.wav");
    assert_eq!(call.file_type, "audio/wav");
    assert_eq!(
        call.file_bytes,
        pcm16_to_wav_bytes(&segment(7).pcm16, PCM_SAMPLE_RATE_HZ),
        "the WAV is the in-memory, byte-exact container"
    );
    assert_eq!(gateway.chat_calls().len(), 0, "the groq path never chats");
    assert_eq!(gateway.probe_calls().len(), 0, "no probe on the groq path");
}

#[test]
fn groq_path_uses_the_configured_model_and_omits_language_for_auto_detect() {
    let gateway =
        FakeGateway::default().with_multipart(vec![Ok(verbose_value("text", Vec::new()))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = groq_config();
    config.chunked_asr_model = "  whisper-large-v3  ".to_owned();
    // Unknown UI language → `groq_language` → "" → the field is OMITTED.
    config.target_language = "Klingon".to_owned();
    engine.start(config).expect("groq start must arm");

    let emissions = engine.process(&segment(1)).expect("groq path succeeds");
    assert_eq!(emissions[0].words.len(), 0, "no vendor words in the body");

    let calls = gateway.multipart_calls();
    assert_eq!(
        calls[0].fields,
        [
            ("model".to_owned(), "whisper-large-v3".to_owned()),
            ("response_format".to_owned(), "verbose_json".to_owned()),
            ("timestamp_granularities[]".to_owned(), "word".to_owned()),
        ],
        "model is trimmed; an unmapped language VANISHES instead of being sent empty"
    );
}

// ============================================================================
// chat (classic) path
// ============================================================================

#[test]
fn chat_happy_path_builds_the_classic_payload_and_emits_one_final_phrase() {
    let gateway = FakeGateway::default().with_chat(vec![Ok(completion_value(RAW_TEXT))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    engine.start(config).expect("chat start must arm");

    let emissions = engine
        .process(&segment(4))
        .expect("cleanup `off` hands back the stage-1 text");

    assert_eq!(emissions.len(), 1);
    let emission = &emissions[0];
    assert_eq!(
        emission.text, "مرحبا بالعالم",
        "stage-1 text is TRIMMED and returned as the product when cleanup is off"
    );
    assert_eq!(emission.segment_seq, 4);
    assert_eq!(emission.emission_seq, -1);
    assert_eq!(emission.kind, EmissionKind::Phrase);
    assert!(emission.is_final);
    assert!(
        emission.words.is_empty(),
        "the chat path produces no vendor word timings"
    );

    let calls = gateway.chat_calls();
    assert_eq!(calls.len(), 1, "exactly ONE billable chat dispatch (H6)");
    let call = &calls[0];
    assert_eq!(call.base_url, "https://api.openai.com/v1");
    assert!(call.key_present, "the provider key rides the request");

    let expected_wav = pcm16_to_wav_bytes(&segment(4).pcm16, PCM_SAMPLE_RATE_HZ);
    let expected_b64 = base64_encode(&expected_wav);
    assert_eq!(
        call.payload,
        wire::build_transcription_payload("whisper-1", &expected_b64, Some("openai"), Some("")),
        "the payload must be `build_transcription_payload(model, b64, dialect, target)`"
    );
    assert_eq!(call.payload["model"].as_str(), Some("whisper-1"));
    let content = call.payload["messages"][0]["content"]
        .as_array()
        .expect("content must be a part array");
    assert_eq!(content.len(), 2, "text prompt part + input_audio part");
    assert_eq!(content[0]["type"].as_str(), Some("text"));
    assert_eq!(content[1]["type"].as_str(), Some("input_audio"));
    assert_eq!(content[1]["input_audio"]["format"].as_str(), Some("wav"));
    assert_eq!(
        content[1]["input_audio"]["data"].as_str(),
        Some(expected_b64.as_str()),
        "the audio is the base64 of the in-memory WAV"
    );
    assert_eq!(
        gateway.multipart_calls().len(),
        0,
        "the chat path never opens the multipart route"
    );
}

#[test]
fn missing_transcription_model_fails_before_any_gateway_call() {
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.transcription_model = "   ".to_owned();
    engine.start(config).expect("start is offline");

    assert_eq!(engine.process(&segment(1)), Err(ChunkedError::MissingModel));
    assert_eq!(
        gateway.total_calls(),
        0,
        "the model check runs BEFORE base64, payload building, and the network"
    );
}

#[test]
fn audio_too_large_fires_before_any_gateway_call() {
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.dialect = "mimo-asr".to_owned();
    config.transcription_model = "mimo-v2.5-asr".to_owned();
    engine.start(config).expect("start is offline");

    // 7 MiB of PCM → 7 MiB + 44 WAV → over the mimo-asr H1 cap (7 MB).
    let mut oversized = segment(1);
    oversized.pcm16 = vec![0_u8; wire::MIMO_MAX_AUDIO_BYTES];
    assert_eq!(
        wire::audio_size_limit(Some("mimo-asr")),
        (wire::MIMO_MAX_AUDIO_BYTES, "7 MB"),
        "the H1 cap this assertion depends on"
    );

    assert_eq!(
        engine.process(&oversized),
        Err(ChunkedError::AudioTooLarge { label: "7 MB" })
    );
    assert_eq!(
        gateway.total_calls(),
        0,
        "H1 must fire BEFORE base64 and BEFORE any dispatch"
    );
}

// ============================================================================
// NV-RS10-01 — a stage-2 failure never returns raw text as Ok
// ============================================================================

/// Run one `cloud` scenario whose stage-1 returns [`RAW_TEXT`] and whose
/// stage-2 returns `stage2_verdict`; assert the process verdict is
/// `expected` — and, critically, that it is NOT `Ok`.
fn assert_cloud_stage2_never_returns_raw(stage2_verdict: GatewayVerdict, expected: ChunkedError) {
    let gateway =
        FakeGateway::default().with_chat(vec![Ok(completion_value(RAW_TEXT)), stage2_verdict]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "cloud".to_owned();
    config
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    engine.start(config).expect("start must arm");

    let outcome = engine.process(&segment(11));
    match outcome {
        Ok(emissions) => panic!(
            "NV-RS10-01 VIOLATED: stage-2 failed but `process` returned Ok({emissions:?}) — \
             raw stage-1 text escaped as success"
        ),
        Err(error) => {
            assert_eq!(
                error, expected,
                "a stage-2 failure must propagate UNTOUCHED as the typed error"
            );
            let rendered = format!("{error:?} {error}");
            assert!(
                !rendered.contains("مرحبا"),
                "the raw transcript must never ride the error (D11): {rendered}"
            );
        }
    }
    assert_eq!(
        gateway.chat_calls().len(),
        2,
        "stage 1 then stage 2 — exactly two billable dispatches, no replay"
    );
}

#[test]
fn cloud_stage2_http_rejection_never_returns_raw_text_as_ok() {
    assert_cloud_stage2_never_returns_raw(
        http_reject(500),
        ChunkedError::Transport(AttemptFailure::Definitive(ProviderReject::HttpStatus(500))),
    );
}

#[test]
fn cloud_stage2_transport_failure_never_returns_raw_text_as_ok() {
    assert_cloud_stage2_never_returns_raw(
        transport_timeout(),
        ChunkedError::Transport(AttemptFailure::Transport(ProviderReject::Timeout)),
    );
}

#[test]
fn cloud_stage2_malformed_body_never_returns_raw_text_as_ok() {
    // The stage-2 call SUCCEEDS at the transport level but the body carries
    // no usable content: still an Err, never `Ok(raw)`.
    assert_cloud_stage2_never_returns_raw(
        Ok(shapeless_completion()),
        ChunkedError::UnexpectedResponse,
    );
}

#[test]
fn cloud_stage2_blank_body_never_returns_raw_text_as_ok() {
    // A blank cleaned transcript is an Empty shape, not a licence to fall
    // back to the un-cleaned stage-1 text.
    assert_cloud_stage2_never_returns_raw(Ok(blank_completion()), ChunkedError::UnexpectedResponse);
}

#[test]
fn local_ollama_stage2_failure_never_returns_raw_text_as_ok() {
    let gateway = FakeGateway::default()
        .with_chat(vec![Ok(completion_value(RAW_TEXT)), transport_timeout()])
        .with_probe(vec![Ok(())]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "local-ollama".to_owned();
    engine.start(config).expect("start must arm");

    match engine.process(&segment(12)) {
        Ok(emissions) => panic!(
            "NV-RS10-01 VIOLATED: local stage-2 failed but `process` returned Ok({emissions:?})"
        ),
        Err(error) => assert_eq!(
            error,
            ChunkedError::Transport(AttemptFailure::Transport(ProviderReject::Timeout))
        ),
    }
    let chat = gateway.chat_calls();
    assert_eq!(chat.len(), 2, "stage 1 + stage 2, no silent extra call");
    assert_eq!(
        chat[1].base_url, OLLAMA_BASE_URL,
        "stage 2 for `local-ollama` targets the LOCAL endpoint"
    );
}

// ============================================================================
// cleanup policy: off / unknown / local-ollama / cloud consent
// ============================================================================

#[test]
fn cleanup_off_runs_stage1_only_and_never_reaches_the_stage2_closure() {
    let gateway = FakeGateway::default().with_chat(vec![Ok(completion_value(RAW_TEXT))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "off".to_owned();
    engine.start(config).expect("start must arm");

    let emissions = engine.process(&segment(5)).expect("`off` is not an error");
    assert_eq!(emissions[0].text, "مرحبا بالعالم");

    // Two independent proofs the closure never ran: (1) exactly ONE chat
    // dispatch — stage 2 would be a second one and the double panics on an
    // unscripted call; (2) `stage2()` has NO `off` arm, so ANY invocation
    // would have returned Err(UnknownCleanupMode) and `process` could not
    // have returned Ok.
    assert_eq!(gateway.chat_calls().len(), 1, "stage 1 only");
    assert_eq!(
        gateway.probe_calls().len(),
        0,
        "no presence probe for `off`"
    );
    assert_eq!(gateway.multipart_calls().len(), 0);
}

#[test]
fn unknown_cleanup_mode_fails_closed_without_dispatching_stage2() {
    let gateway = FakeGateway::default().with_chat(vec![Ok(completion_value(RAW_TEXT))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "banana".to_owned();
    engine.start(config).expect("start must arm");

    match engine.process(&segment(6)) {
        Ok(emissions) => {
            panic!("an unknown cleanup mode must NEVER degrade to Ok(raw), got Ok({emissions:?})")
        }
        Err(error) => {
            assert!(
                matches!(&error, ChunkedError::UnknownCleanupMode(reason) if reason.mode() == "banana"),
                "the mode tag must survive into the typed error, got {error:?}"
            );
            let rendered = error.to_string();
            assert!(
                rendered.contains("reason: banana"),
                "the safe mode tag is rendered (HN-RS10-01): {rendered}"
            );
            assert!(!rendered.contains("مرحبا"), "no transcript in the error");
        }
    }
    assert_eq!(
        gateway.chat_calls().len(),
        1,
        "stage 1 ran, but NO stage-2 dispatch may happen for an unknown mode"
    );
    assert_eq!(
        gateway.probe_calls().len(),
        0,
        "and no presence probe either — unknown fails closed, not to a route"
    );
}

#[test]
fn local_ollama_probe_failure_is_presence_unreachable_with_no_stage2_post() {
    let gateway = FakeGateway::default()
        .with_chat(vec![Ok(completion_value(RAW_TEXT))])
        .with_probe(vec![Err(PresenceError)]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "local-ollama".to_owned();
    config.cleanup_model = "llama3-cleanup".to_owned();
    engine.start(config).expect("start must arm");

    match engine.process(&segment(8)) {
        Ok(emissions) => panic!(
            "a failed presence probe must never fall back to raw text, got Ok({emissions:?})"
        ),
        Err(error) => assert_eq!(error, ChunkedError::PresenceUnreachable),
    }

    let probes = gateway.probe_calls();
    assert_eq!(probes.len(), 1, "exactly ONE bounded probe");
    assert_eq!(probes[0].base_url, OLLAMA_BASE_URL);
    assert_eq!(
        probes[0].timeout,
        Duration::from_secs(2),
        "the Python `require_ollama(timeout=2.0)` deadline"
    );
    assert_eq!(
        gateway.chat_calls().len(),
        1,
        "stage 1 only: a dead local endpoint must produce NO stage-2 POST \
         and no silent cloud fallback (D6)"
    );
}

#[test]
fn local_ollama_probe_ok_runs_stage2_keyless_with_the_cleanup_model() {
    let gateway = FakeGateway::default()
        .with_chat(vec![
            Ok(completion_value(RAW_TEXT)),
            Ok(completion_value("  نص منظف  ")),
        ])
        .with_probe(vec![Ok(())]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "local-ollama".to_owned();
    config.cleanup_model = "llama3-cleanup".to_owned();
    config.post_model = "post-fallback".to_owned();
    config.target_language = "Arabic".to_owned();
    engine.start(config).expect("start must arm");

    let emissions = engine.process(&segment(9)).expect("stage 2 succeeded");
    assert_eq!(
        emissions[0].text, "نص منظف",
        "the CLEANED text is the product"
    );

    let chat = gateway.chat_calls();
    assert_eq!(chat.len(), 2, "stage 1 + stage 2");
    let stage2 = &chat[1];
    assert_eq!(
        stage2.base_url, OLLAMA_BASE_URL,
        "the local constant endpoint"
    );
    assert!(
        !stage2.key_present,
        "a local endpoint must NEVER receive an Authorization key (D2)"
    );
    assert_eq!(stage2.payload["model"].as_str(), Some("llama3-cleanup"));
    assert_eq!(
        stage2.payload["messages"][0]["content"].as_str(),
        Some(
            // Stage 1 TRIMS (`completion_text`), so the raw handed to the
            // prompt builder is the trimmed transcript.
            wire::post_process_prompt(TRIMMED_RAW, Some("Arabic")).as_str()
        ),
        "stage 2 carries `post_process_prompt(raw, target)` verbatim"
    );
    assert_eq!(stage2.payload["messages"][0]["role"].as_str(), Some("user"));
}

#[test]
fn local_ollama_falls_back_to_post_model_then_fails_closed_without_one() {
    // Case A: `cleanup_model` empty → the configured `post_model` is used.
    let gateway = FakeGateway::default()
        .with_chat(vec![
            Ok(completion_value(RAW_TEXT)),
            Ok(completion_value("ok")),
        ])
        .with_probe(vec![Ok(())]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());
    let mut config = chat_config();
    config.cleanup_mode = "local-ollama".to_owned();
    config.cleanup_model = String::new();
    config.post_model = "post-fallback".to_owned();
    engine.start(config).expect("start must arm");
    engine
        .process(&segment(1))
        .expect("fallback model path must work");
    let chat = gateway.chat_calls();
    assert_eq!(chat[1].payload["model"].as_str(), Some("post-fallback"));

    // Case B: BOTH models empty → MissingModel AFTER the probe, BEFORE the POST.
    let gateway = FakeGateway::default()
        .with_chat(vec![Ok(completion_value(RAW_TEXT))])
        .with_probe(vec![Ok(())]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());
    let mut config = chat_config();
    config.cleanup_mode = "local-ollama".to_owned();
    config.cleanup_model = String::new();
    config.post_model = "   ".to_owned();
    engine.start(config).expect("start must arm");

    assert_eq!(engine.process(&segment(2)), Err(ChunkedError::MissingModel));
    assert_eq!(
        gateway.chat_calls().len(),
        1,
        "stage 1 only — NO stage-2 POST"
    );
    assert_eq!(gateway.probe_calls().len(), 1, "the probe still ran first");
}

#[test]
fn groq_cloud_cleanup_without_consent_is_rejected_before_any_dispatch_with_zero_calls() {
    // F-RS13-01 consent FIRST — the gate sits at the very TOP of `process`,
    // so for groq-whisper + cleanup `cloud` a refused verdict precedes even
    // the Groq ASR stage 1: NOTHING is dispatched at all (chat 0, multipart
    // 0, probe 0). This supersedes the earlier "stage 1 still runs" reading
    // (report rust-rewrite-phase13 deviation D2), which the worker's
    // consent-FIRST placement made obsolete. The gateway is deliberately
    // left UNSCRIPTED: any dispatch at all panics from inside the double.
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = groq_config();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_owned();
    config.gemini_enabled = false;
    config.cleanup_mode = "cloud".to_owned();
    config.post_model = "gemini-2.0-flash".to_owned();
    engine.start(config).expect("groq start must arm");

    match engine.process(&segment(13)) {
        Ok(emissions) => panic!(
            "F-2 VIOLATED: Gemini-bound cloud cleanup ran without consent and returned Ok({emissions:?})"
        ),
        Err(error) => {
            assert_eq!(error, ChunkedError::ConsentRequired);
            assert_eq!(error.to_string(), CONSENT_MESSAGE);
        }
    }
    assert_eq!(
        gateway.chat_calls().len(),
        0,
        "ZERO calls on the Gemini-bound route: the consent gate precedes the request"
    );
    assert_eq!(gateway.probe_calls().len(), 0, "and no probe");
    assert_eq!(
        gateway.multipart_calls().len(),
        0,
        "consent precedes stage 1 too — the Groq ASR must NOT run either"
    );
    assert_eq!(gateway.total_calls(), 0, "zero gateway calls, end to end");
}

#[test]
fn gemini_route_with_consent_reaches_stage2_on_the_configured_endpoint() {
    let gateway = FakeGateway::default()
        .with_multipart(vec![Ok(verbose_value("raw text", Vec::new()))])
        .with_chat(vec![Ok(completion_value("منظف"))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = groq_config();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_owned();
    config.gemini_enabled = true;
    config.cleanup_mode = "cloud".to_owned();
    config.post_model = "gemini-2.0-flash".to_owned();
    engine.start(config).expect("groq start must arm");

    let emissions = engine.process(&segment(14)).expect("consented route runs");
    assert_eq!(emissions[0].text, "منظف");

    let chat = gateway.chat_calls();
    assert_eq!(chat.len(), 1, "exactly the ONE consented stage-2 call");
    assert_eq!(
        chat[0].base_url,
        "https://generativelanguage.googleapis.com/v1beta/openai"
    );
    assert_eq!(chat[0].payload["model"].as_str(), Some("gemini-2.0-flash"));
}

// ============================================================================
// F-RS13-01 — consent FIRST: a refused gate records ZERO gateway calls
// ============================================================================
//
// The consent gate sits at the TOP of `process`, before the model check,
// the H1 size gate, and ANY dispatch, so a Gemini-bound destination without
// consent can no longer spend even one stage-1 call — closing the earlier
// "zero stage-2 calls only" deviation (report rust-rewrite-phase13, D2).

#[test]
fn chat_stage1_to_google_gemini_without_consent_is_consent_required_with_zero_calls() {
    // PRESET rule (F-2): the `google-gemini` provider id alone makes the
    // route Gemini-bound — consent FIRST, so stage 1 never exists.
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.chunked_engine = "google-gemini".to_owned();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_owned();
    config.gemini_enabled = false;
    engine
        .start(config)
        .expect("a keyless chat engine arms offline");

    match engine.process(&segment(19)) {
        Ok(emissions) => panic!(
            "F-2 VIOLATED: Gemini chat stage-1 ran without consent and returned Ok({emissions:?})"
        ),
        Err(error) => {
            assert_eq!(error, ChunkedError::ConsentRequired);
            assert_eq!(error.to_string(), CONSENT_MESSAGE);
        }
    }
    assert_eq!(
        gateway.total_calls(),
        0,
        "the gate precedes the model check, the H1 size gate, and EVERY dispatch: \
         no chat, no multipart, no probe — zero gateway calls"
    );
}

#[test]
fn chat_stage1_to_a_gemini_host_base_without_consent_is_consent_required_with_zero_calls() {
    // ENDPOINT rule (F-2): a hand-edited Custom URL on the Gemini HOST is
    // Gemini-bound traffic too, even though the provider id is NOT the
    // preset — same fail-closed verdict, same zero-call receipt.
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config(); // provider id `custom` — not `google-gemini`
    config.provider_id = "custom".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_owned();
    config.gemini_enabled = false;
    engine.start(config).expect("start is offline by contract");

    match engine.process(&segment(20)) {
        Ok(emissions) => panic!(
            "F-2 VIOLATED: a Gemini-host base bypassed the consent gate and returned Ok({emissions:?})"
        ),
        Err(error) => {
            assert_eq!(error, ChunkedError::ConsentRequired);
            assert_eq!(error.to_string(), CONSENT_MESSAGE);
        }
    }
    assert_eq!(
        gateway.total_calls(),
        0,
        "the host rule fires before any dispatch — zero gateway calls"
    );
}

#[test]
fn chat_stage1_to_percent_encoded_and_trailing_dot_gemini_hosts_is_consent_required_with_zero_calls(
) {
    // F-RS13-02 host canonicalization: the `url` crate percent-decodes the
    // host it actually dials and DNS ignores ONE trailing root-label dot, so
    // BOTH spellings below reach the REAL Gemini host. Neither may escape the
    // consent gate — same verdict, same zero-call receipt, per spelling.
    let spellings = [
        "https://generativelanguage%2Egoogleapis%2Ecom/v1beta/openai",
        "https://generativelanguage.googleapis.com./v1",
    ];
    for (index, base_url) in spellings.iter().enumerate() {
        let gateway = FakeGateway::default();
        let mut engine = ChunkedEngine::new(&gateway, open_gate());

        let mut config = chat_config(); // provider id `custom` — NOT the preset
        config.provider_id = "custom".to_owned();
        config.provider_base_url = (*base_url).to_owned();
        config.gemini_enabled = false;
        engine.start(config).expect("start is offline by contract");

        match engine.process(&segment(22 + index as i64)) {
            Ok(emissions) => panic!(
                "F-2 VIOLATED: the canonicalized Gemini spelling {base_url} bypassed \
                 the consent gate and returned Ok({emissions:?})"
            ),
            Err(error) => {
                assert_eq!(error, ChunkedError::ConsentRequired, "for {base_url}");
                assert_eq!(error.to_string(), CONSENT_MESSAGE, "for {base_url}");
            }
        }
        assert_eq!(
            gateway.total_calls(),
            0,
            "the canonical host rule fires BEFORE any dispatch for {base_url} — zero \
             gateway calls (no chat, no multipart, no probe)"
        );
    }
}

#[test]
fn chat_stage1_to_uts46_confusable_gemini_hosts_is_consent_required_with_zero_calls() {
    // F-RS13-03 UTS46 letter mappings: `url` converts the host it actually
    // dials with the SAME UTS46 tables this gate runs, so a LONG S
    // (U+017F -> `s`), a FULLWIDTH letter (U+FF47 -> `g`) and a MATHEMATICAL
    // alphanumeric (U+1D454 -> `g`) all reach the REAL Gemini host. Each
    // spelling must fail closed with `ConsentRequired` and ZERO gateway
    // calls — the double is deliberately UNSCRIPTED, so any dispatch at all
    // panics from inside it.
    let spellings = [
        "https://generativelanguage.googleapi\u{017f}.com/v1beta/openai",
        "https://generativelanguage.\u{ff47}oogleapis.com/v1beta/openai",
        "https://generativelanguage.\u{1d454}oogleapis.com/v1beta/openai",
    ];
    for (index, base_url) in spellings.iter().enumerate() {
        let gateway = FakeGateway::default();
        let mut engine = ChunkedEngine::new(&gateway, open_gate());

        let mut config = chat_config(); // provider id `custom` — NOT the preset
        config.provider_id = "custom".to_owned();
        config.provider_base_url = (*base_url).to_owned();
        config.gemini_enabled = false;
        engine.start(config).expect("start is offline by contract");

        match engine.process(&segment(25 + index as i64)) {
            Ok(emissions) => panic!(
                "F-2 VIOLATED: the UTS46-confusable Gemini spelling {base_url} bypassed \
                 the consent gate and returned Ok({emissions:?})"
            ),
            Err(error) => {
                assert_eq!(error, ChunkedError::ConsentRequired, "for {base_url}");
                assert_eq!(error.to_string(), CONSENT_MESSAGE, "for {base_url}");
            }
        }
        assert_eq!(
            gateway.total_calls(),
            0,
            "the canonicalized confusable host fires BEFORE any dispatch for {base_url} — \
             zero gateway calls (no chat, no multipart, no probe)"
        );
    }
}

#[test]
fn chat_stage1_to_a_backslash_gemini_route_is_consent_required_with_zero_calls() {
    // F-RS13-04 `\`-as-`/` authority termination: the WHATWG parser treats a
    // backslash as an authority/path separator for special schemes, so the
    // transport dials the REAL Gemini host from every spelling below. The gate
    // runs the SAME parser (`gemini_gate::host_of` -> `url::Url::parse`), so
    // each spelling must fail closed with `ConsentRequired` and ZERO gateway
    // calls — the double is deliberately UNSCRIPTED, so any dispatch at all
    // panics from inside it.
    let spellings = [
        "https:\\generativelanguage.googleapis.com\\v1beta\\openai",
        "https:\\\\generativelanguage.googleapis.com\\v1",
        "https://generativelanguage.googleapis.com\\v1beta\\openai",
    ];
    for (index, base_url) in spellings.iter().enumerate() {
        let gateway = FakeGateway::default();
        let mut engine = ChunkedEngine::new(&gateway, open_gate());

        let mut config = chat_config(); // provider id `custom` — NOT the preset
        config.provider_id = "custom".to_owned();
        config.provider_base_url = (*base_url).to_owned();
        config.gemini_enabled = false;
        engine.start(config).expect("start is offline by contract");

        match engine.process(&segment(30 + index as i64)) {
            Ok(emissions) => panic!(
                "F-2 VIOLATED: the backslash Gemini route {base_url:?} bypassed the \
                 consent gate and returned Ok({emissions:?})"
            ),
            Err(error) => {
                assert_eq!(error, ChunkedError::ConsentRequired, "for {base_url:?}");
                assert_eq!(error.to_string(), CONSENT_MESSAGE, "for {base_url:?}");
            }
        }
        assert_eq!(
            gateway.total_calls(),
            0,
            "the backslash-as-slash host rule fires BEFORE any dispatch for {base_url:?} — \
             zero gateway calls (no chat, no multipart, no probe)"
        );
    }
}

#[test]
fn chat_stage1_to_tab_lf_cr_gemini_routes_is_consent_required_with_zero_calls() {
    // F-RS13-04 tab/LF/CR preprocessing: U+0009/U+000A/U+000D are removed
    // from the WHOLE input before the authority is split — the exact
    // preprocessing the wire applies — so each control-character spelling
    // below reaches the REAL Gemini host through the same `url::Url::parse`
    // the transport dials with. Each must fail closed with `ConsentRequired`
    // and ZERO gateway calls (the double stays UNSCRIPTED: any dispatch at
    // all panics from inside it).
    let spellings = [
        "https://generativelanguage.\tgoogleapis.com/v1",
        "https://generativelanguage.\ngoogleapis.com/v1",
        "https://generativelanguage.\rgoogleapis.com/v1",
        "https://generativelanguage.googleapis.com\t/v1beta/openai",
    ];
    for (index, base_url) in spellings.iter().enumerate() {
        let gateway = FakeGateway::default();
        let mut engine = ChunkedEngine::new(&gateway, open_gate());

        let mut config = chat_config(); // provider id `custom` — NOT the preset
        config.provider_id = "custom".to_owned();
        config.provider_base_url = (*base_url).to_owned();
        config.gemini_enabled = false;
        engine.start(config).expect("start is offline by contract");

        match engine.process(&segment(34 + index as i64)) {
            Ok(emissions) => panic!(
                "F-2 VIOLATED: the control-character Gemini route {base_url:?} bypassed \
                 the consent gate and returned Ok({emissions:?})"
            ),
            Err(error) => {
                assert_eq!(error, ChunkedError::ConsentRequired, "for {base_url:?}");
                assert_eq!(error.to_string(), CONSENT_MESSAGE, "for {base_url:?}");
            }
        }
        assert_eq!(
            gateway.total_calls(),
            0,
            "the tab/LF/CR-preprocessed host rule fires BEFORE any dispatch for \
             {base_url:?} — zero gateway calls (no chat, no multipart, no probe)"
        );
    }
}

#[test]
fn groq_with_cleanup_off_still_transcribes_without_gemini_consent() {
    // The gate is SCOPED (F-RS13-01): groq-whisper stage 1 + cleanup `off`
    // touches no Gemini-bound destination, so this session MUST still
    // transcribe even with `gemini_enabled == false` and a Gemini chat
    // provider in the snapshot — consent widens the block, never the leak.
    let gateway =
        FakeGateway::default().with_multipart(vec![Ok(verbose_value("مرحبا بالعالم", Vec::new()))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = groq_config();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_owned();
    config.gemini_enabled = false;
    config.cleanup_mode = "off".to_owned();
    engine
        .start(config)
        .expect("groq start with a key must arm");

    let emissions = engine
        .process(&segment(21))
        .expect("groq stage-1 with cleanup `off` is ungated and must still transcribe");

    assert_eq!(emissions.len(), 1, "one segment → one final phrase");
    assert_eq!(emissions[0].text, "مرحبا بالعالم");
    assert_eq!(emissions[0].segment_seq, 21);
    assert_eq!(emissions[0].kind, EmissionKind::Phrase);

    let multipart = gateway.multipart_calls();
    assert_eq!(
        multipart.len(),
        1,
        "exactly ONE Groq ASR dispatch — the ungated scope actually transcribes"
    );
    assert_eq!(
        multipart[0].base_url, "https://api.groq.com/openai/v1",
        "and it is the registry ASR endpoint, never the Gemini chat base"
    );
    assert!(multipart[0].key_present, "the groq key rides the request");
    assert_eq!(
        gateway.chat_calls().len(),
        0,
        "cleanup `off` runs no chat stage"
    );
    assert_eq!(gateway.probe_calls().len(), 0, "and no presence probe");
}

// ============================================================================
// blank output + D11 key/transcript hygiene
// ============================================================================

#[test]
fn blank_chat_completion_is_a_typed_error_never_a_silent_empty_result() {
    // `completion_text` reports `Empty` for blank content and the chat path
    // maps that to `UnexpectedResponse` — Python `llm_api._completion_text`
    // raises "empty completion." there too. A blank BODY must never be
    // silently reinterpreted as "the user said nothing".
    let gateway = FakeGateway::default().with_chat(vec![Ok(completion_value("   \n\t  "))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "off".to_owned();
    engine.start(config).expect("start must arm");

    assert_eq!(
        engine.process(&segment(15)),
        Err(ChunkedError::UnexpectedResponse),
        "a blank completion is an error, not Ok(vec![]) and never raw text"
    );
    assert_eq!(gateway.chat_calls().len(), 1);
}

#[test]
fn groq_stage1_with_empty_vendor_text_emits_nothing() {
    // The `Ok(vec![])` branch Python documents is reached when the ASR body
    // itself carries no text (only whitespace) — nothing to emit, no error.
    let gateway =
        FakeGateway::default().with_multipart(vec![Ok(verbose_value("   \n", Vec::new()))]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = groq_config();
    config.cleanup_mode = "off".to_owned();
    engine.start(config).expect("start must arm");

    let emissions = engine.process(&segment(18)).expect("blank is legal here");
    assert!(
        emissions.is_empty(),
        "an empty vendor transcript emits NOTHING (Python returns [])"
    );
    assert_eq!(gateway.multipart_calls().len(), 1);
}

#[test]
fn api_key_values_and_transcripts_never_reach_a_debug_or_display_string() {
    let gateway = FakeGateway::default().with_chat(vec![transport_timeout()]);
    let mut engine = ChunkedEngine::new(&gateway, open_gate());

    let mut config = chat_config();
    config.cleanup_mode = "cloud".to_owned();
    config
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    config
        .api_keys
        .insert("groq".to_owned(), SENTINEL_KEY.to_owned());

    // D11: the config's MANUAL Debug redacts the whole key map.
    let rendered_config = format!("{config:?}");
    assert!(
        !rendered_config.contains(SENTINEL_KEY),
        "the key map must be redacted: {rendered_config}"
    );
    assert!(
        rendered_config.contains("<redacted>"),
        "the redaction marker must be visible: {rendered_config}"
    );

    engine.start(config).expect("start must arm");
    let error = engine
        .process(&segment(16))
        .expect_err("a transport failure surfaces as Err");
    let rendered_error = format!("{error:?} {error}");
    assert!(
        !rendered_error.contains(SENTINEL_KEY),
        "an error must never carry key material: {rendered_error}"
    );

    // Segment and emission Debugs redact their transcript-bearing fields.
    let rendered_segment = format!("{:?}", segment(17));
    assert!(
        !rendered_segment.contains("0, 1, 2, 3"),
        "pcm16 bytes must not be echoed: {rendered_segment}"
    );

    let emission = wl_domain::dictation::EmissionOut {
        text: RAW_TEXT.to_owned(),
        words: vec![WordSpan {
            start_ms: 0,
            end_ms: 100,
            text: "secret-word".to_owned(),
        }],
        segment_seq: 17,
        ..wl_domain::dictation::EmissionOut::default()
    };
    let rendered_emission = format!("{emission:?}");
    assert!(
        !rendered_emission.contains("مرحبا"),
        "the emission text must be redacted: {rendered_emission}"
    );
    assert!(
        !rendered_emission.contains("secret-word"),
        "word text must be redacted: {rendered_emission}"
    );
    assert!(rendered_emission.contains("<redacted>"));
}

// ============================================================================
// D6 quota admission (A6 §6 / proposal a6-quota-wire) — a refusal dispatches
// NOTHING and names no other engine; a consent refusal KEEPS the reserve.
// ============================================================================

#[test]
fn exhausted_quota_returns_quota_exhausted_with_zero_gateway_and_zero_asr_calls() {
    // `groq-whisper.day = 1` against the 10-second Groq bill FLOOR: the very
    // FIRST segment (10 units) overruns `0 + 10 > 1`, so the admission pair
    // refuses before ANY state is charged. Both doubles are UNSCRIPTED — a
    // single chat / multipart (ASR) / probe byte would panic inside them.
    let gate = gate_for("groq-whisper", limit_overrides("groq-whisper.day", 1));
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, gate.clone());

    // The config is ALSO consent-refused (Gemini-bound cloud cleanup without
    // consent): D6 order pins the quota refusal FIRST (N-W1 — Python charges
    // in the session before `engine.process` runs consent), and the verdict
    // carries only `reset_at` — no alternate engine, so failover stays
    // unrepresentable (A3 R1).
    let mut config = groq_config();
    config.cleanup_mode = "cloud".to_owned();
    config.post_model = "gemini-2.0-flash".to_owned();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_owned();
    config.gemini_enabled = false;
    engine
        .start(config)
        .expect("groq start with a key must arm");

    assert_eq!(
        engine.process(&segment(1)),
        Err(ChunkedError::QuotaExhausted { reset_at: 0 }),
        "the blocking window's raw reset_at is 0 — an honest unknown-reset blank"
    );
    assert_eq!(
        gateway.multipart_calls().len(),
        0,
        "ZERO ASR calls: the Groq transcription route never runs"
    );
    assert_eq!(
        gateway.total_calls(),
        0,
        "ZERO gateway calls: no chat, no multipart, no probe on a refusal"
    );
    assert_eq!(
        window_used(&gate, "groq-whisper", WINDOW_DAY),
        0,
        "a refusal never charges — the budget is untouched"
    );

    // The refusal is TERMINAL for the segment: it repeats verbatim instead
    // of degrading into a consent verdict, a dispatch, or a fallback.
    assert_eq!(
        engine.process(&segment(2)),
        Err(ChunkedError::QuotaExhausted { reset_at: 0 })
    );
    assert_eq!(gateway.total_calls(), 0, "still zero calls on the retry");
}

#[test]
fn a_budget_of_one_is_consumed_by_the_first_dispatch_and_blocks_the_second() {
    // Two chunked workers share ONE ledger (parity: `WORKER_COUNT` for
    // chunked is 2): the FIRST segment's pre-dispatch reserve spends the
    // whole `day` budget of one, so the SECOND admission must refuse —
    // exactly ONE billable dispatch, never two (A6 s6.2-1 double-spend).
    let gate = gate_for("openai", limit_overrides("openai.day", 1));
    let gateway = FakeGateway::default().with_chat(vec![Ok(completion_value(RAW_TEXT))]);
    let mut engine = ChunkedEngine::new(&gateway, gate.clone());

    let mut config = chat_config();
    config
        .api_keys
        .insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    engine.start(config).expect("start must arm");

    let first = engine
        .process(&segment(1))
        .expect("the budget of one fits the first unit");
    assert_eq!(first[0].text, "مرحبا بالعالم");
    assert_eq!(
        window_used(&gate, "openai", WINDOW_DAY),
        1,
        "the reserve pair charged ONE unit BEFORE the dispatch"
    );

    assert_eq!(
        engine.process(&segment(2)),
        Err(ChunkedError::QuotaExhausted { reset_at: 0 }),
        "the spent budget refuses the next unit"
    );
    assert_eq!(
        gateway.chat_calls().len(),
        1,
        "exactly ONE billable dispatch: the refusal adds no call (H6/D6)"
    );
    assert_eq!(
        gateway.multipart_calls().len(),
        0,
        "no ASR on the chat path"
    );
    assert_eq!(gateway.probe_calls().len(), 0, "and no presence probe");
}

#[test]
fn consent_refusal_after_reserve_keeps_the_charge() {
    // N-W1 / A6 s6.2-4: the reserve pair runs BEFORE the consent gate and
    // has NO refund path (Python keeps a pre-dispatch reservation), so a
    // consent refusal must leave the day window CHARGED while dispatching
    // NOTHING — the gateway is UNSCRIPTED, any byte panics inside the double.
    let gate = gate_for("google-gemini", limit_overrides("google-gemini.day", 10));
    let gateway = FakeGateway::default();
    let mut engine = ChunkedEngine::new(&gateway, gate.clone());

    let mut config = chat_config();
    config.chunked_engine = "google-gemini".to_owned();
    config.provider_id = "google-gemini".to_owned();
    config.provider_base_url = "https://generativelanguage.googleapis.com/v1beta/openai".to_owned();
    config.gemini_enabled = false;
    engine
        .start(config)
        .expect("a keyless chat engine arms offline");

    assert_eq!(
        engine.process(&segment(1)),
        Err(ChunkedError::ConsentRequired)
    );
    assert_eq!(
        gateway.total_calls(),
        0,
        "a refused consent gate dispatches NOTHING"
    );
    assert_eq!(
        window_used(&gate, "google-gemini", WINDOW_DAY),
        1,
        "the pre-consent reservation is KEPT — a consent refusal never refunds it"
    );

    // The kept charge is REAL budget: the second refusal charges AGAIN
    // (used = 2) instead of silently re-admitting for free.
    assert_eq!(
        engine.process(&segment(2)),
        Err(ChunkedError::ConsentRequired)
    );
    assert_eq!(window_used(&gate, "google-gemini", WINDOW_DAY), 2);
    assert_eq!(gateway.total_calls(), 0, "still zero dispatches");
}
