//! Phase 21 — fake-only `DictationSession` end-to-end integration tests
//! (`dictation_session.py` parity, D5/D6/D10/M2).
//!
//! ZERO OS calls: every port (`AudioCapturePort`, `AsrEnginePort`,
//! `ProviderGatewayPort`, `VadScorerPort`, `SessionUiPort`, `LiveDecoderPort`,
//! `LiveTransportPort`, `ForegroundPort`, `ClipboardPort`, `InjectorPort`,
//! `SleeperPort`) is an in-memory fake. Local model store tests use a private
//! RAII temp directory and never touch `%LOCALAPPDATA%\WhisperLive`.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wl_app::error::InjectionError;
use wl_app::injection::focus_guard::FocusGuard;
use wl_app::ports::{
    AuthHeader, LiveConnection, LiveDecoderPort, LiveEndpoint, LiveTransportPort, KEYEVENTF_UNICODE,
};
use wl_app::usecases::cleanup::OLLAMA_BASE_URL;
use wl_app::usecases::quota_gate::{QuotaGate, SharedQuotaGate};
use wl_app::usecases::segment_queue::{SegmentQueue, SegmentTake};
use wl_app::{
    ActorClock, AsrEnginePort, AsrFailure, AudioBlockSink, AudioCapturePort, BlockQueue, BlockTake,
    ClipboardPort, CopyError, DictationSession, ForegroundPort, InjectorPort, InputEvent,
    ModelManifest, ModelVerifyError, PolishOutcome, PresenceError, ProviderGatewayPort,
    RecorderError, SessionEngineError, SessionFactories, SessionPreflightError,
    SessionSegmentEngine, SessionStartError, SessionTyperPort, SessionUiPort, SleeperPort,
    SpanRegistry, TyperActor, TyperActorDeps, VadScorerPort, VerifiedModelStorePort, WindowToken,
    MAX_GAP_SUBMISSIONS, REPLACE_EXPERIMENTAL,
};
use wl_domain::live::{LiveCommand, LiveServerEvent, TransportFailure};
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::{
    base64_encode, build_session_config, pcm16_to_wav_bytes, rust_default_manifest, EmissionKind,
    EmissionOut, Map, SegmentIn, SegmentStatus, SessionState, VadConfig, Value, WordSpan,
    BLOCK_QUEUE_MAX, PCM_SAMPLE_RATE_HZ, QUOTA_OFFERING_OPTIONS, WINDOW_BYTES,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

struct TempModelStore {
    root: PathBuf,
}

impl TempModelStore {
    fn with_base_model(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "wl_qa_phase21_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        let model_dir = root.join("whisper-base");
        fs::create_dir_all(&model_dir).expect("create temp model dir");
        fs::write(model_dir.join("ggml-base.bin"), b"fake-ggml-header").expect("write model file");
        Self { root }
    }

    fn path_str(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }
}

impl Drop for TempModelStore {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct FakeCapture {
    sink: Mutex<Option<AudioBlockSink>>,
    start_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    preloaded_on_start: Mutex<Vec<Vec<u8>>>,
    on_stop: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl FakeCapture {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn push_block(&self, bytes: Vec<u8>) {
        if let Some(sink) = lock(&self.sink).as_ref() {
            sink(bytes);
        }
    }

    fn preload_on_start(&self, blocks: Vec<Vec<u8>>) {
        *lock(&self.preloaded_on_start) = blocks;
    }

    fn set_on_stop(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.on_stop) = Some(hook);
    }

    fn start_calls(&self) -> usize {
        self.start_calls.load(Ordering::SeqCst)
    }

    fn stop_calls(&self) -> usize {
        self.stop_calls.load(Ordering::SeqCst)
    }
}

impl AudioCapturePort for FakeCapture {
    fn start_block_stream(&self, on_block: AudioBlockSink) -> Result<(), RecorderError> {
        self.start_calls.fetch_add(1, Ordering::SeqCst);
        let preloaded = std::mem::take(&mut *lock(&self.preloaded_on_start));
        for block in &preloaded {
            on_block(block.clone());
        }
        *lock(&self.sink) = Some(on_block);
        Ok(())
    }

    fn stop_block_stream(&self) -> Result<(), RecorderError> {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        *lock(&self.sink) = None;
        if let Some(hook) = lock(&self.on_stop).clone() {
            hook();
        }
        Ok(())
    }
}

#[derive(Default)]
struct FakeUi {
    statuses: Mutex<Vec<(String, String)>>,
    beeps: Mutex<Vec<(u32, u32)>>,
    hide_count: AtomicUsize,
    finished_count: AtomicUsize,
}

impl FakeUi {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn statuses(&self) -> Vec<(String, String)> {
        lock(&self.statuses).clone()
    }

    fn beeps(&self) -> Vec<(u32, u32)> {
        lock(&self.beeps).clone()
    }

    fn hide_count(&self) -> usize {
        self.hide_count.load(Ordering::SeqCst)
    }

    fn finished_count(&self) -> usize {
        self.finished_count.load(Ordering::SeqCst)
    }
}

impl SessionUiPort for FakeUi {
    fn set_status(&self, message: &str, state: &str) {
        lock(&self.statuses).push((message.to_owned(), state.to_owned()));
    }

    fn show_indicator(&self, _title: &str, _detail: &str, _state: &str) {}

    fn hide_indicator(&self) {
        self.hide_count.fetch_add(1, Ordering::SeqCst);
    }

    fn beep(&self, freq_hz: u32, duration_ms: u32) {
        lock(&self.beeps).push((freq_hz, duration_ms));
    }

    fn is_exiting(&self) -> bool {
        false
    }

    fn set_processing(&self, _active: bool) {}

    fn on_processing_finished(&self) {
        self.finished_count.fetch_add(1, Ordering::SeqCst);
    }
}

struct ScriptedVadScorer {
    scores: VecDeque<f32>,
}

impl ScriptedVadScorer {
    fn new(scores: Vec<f32>) -> Self {
        Self {
            scores: scores.into(),
        }
    }
}

impl VadScorerPort for ScriptedVadScorer {
    fn score_window(&mut self, _samples_512: &[f32]) -> f32 {
        self.scores.pop_front().unwrap_or(0.0)
    }
}

#[derive(Default)]
struct FakeAsr {
    probe_err: Mutex<Option<AsrFailure>>,
    transcribe_count: AtomicUsize,
    model_paths: Mutex<Vec<PathBuf>>,
    transcripts: Mutex<VecDeque<Result<String, AsrFailure>>>,
}

impl FakeAsr {
    fn ready() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn unavailable() -> Arc<Self> {
        Arc::new(Self {
            probe_err: Mutex::new(Some(AsrFailure::BackendUnavailable)),
            ..Self::default()
        })
    }

    fn script_transcript(&self, res: Result<String, AsrFailure>) {
        lock(&self.transcripts).push_back(res);
    }

    fn transcribe_count(&self) -> usize {
        self.transcribe_count.load(Ordering::SeqCst)
    }

    fn model_paths(&self) -> Vec<PathBuf> {
        lock(&self.model_paths).clone()
    }
}

impl AsrEnginePort for FakeAsr {
    fn probe_backend(&self) -> Result<(), AsrFailure> {
        match *lock(&self.probe_err) {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn transcribe_pcm16(
        &self,
        model_path: &Path,
        _samples_16k_mono: &[i16],
    ) -> Result<String, AsrFailure> {
        self.transcribe_count.fetch_add(1, Ordering::SeqCst);
        lock(&self.model_paths).push(model_path.to_path_buf());
        lock(&self.transcripts)
            .pop_front()
            .expect("UNSCRIPTED FakeAsr::transcribe_pcm16")
    }
}

type ChatHandler =
    Arc<dyn Fn(&str, &Value) -> Result<Value, AttemptFailure<ProviderReject>> + Send + Sync>;

#[derive(Default)]
struct FakeGateway {
    chat_calls: Mutex<Vec<(String, Value)>>,
    probe_calls: Mutex<Vec<String>>,
    chat_script: Mutex<VecDeque<Result<Value, AttemptFailure<ProviderReject>>>>,
    probe_script: Mutex<VecDeque<Result<(), PresenceError>>>,
    chat_handler: Mutex<Option<ChatHandler>>,
}

impl FakeGateway {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn script_chat(&self, res: Result<Value, AttemptFailure<ProviderReject>>) {
        lock(&self.chat_script).push_back(res);
    }

    fn script_probe(&self, res: Result<(), PresenceError>) {
        lock(&self.probe_script).push_back(res);
    }

    fn set_chat_handler(&self, handler: ChatHandler) {
        *lock(&self.chat_handler) = Some(handler);
    }

    fn chat_count(&self) -> usize {
        lock(&self.chat_calls).len()
    }

    fn probe_calls(&self) -> Vec<String> {
        lock(&self.probe_calls).clone()
    }
}

impl ProviderGatewayPort for FakeGateway {
    fn chat_completion(
        &self,
        base_url: &str,
        _api_key: Option<&str>,
        payload: &Value,
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        lock(&self.chat_calls).push((base_url.to_owned(), payload.clone()));
        let handler = lock(&self.chat_handler).clone();
        if let Some(handler) = handler {
            return handler(base_url, payload);
        }
        lock(&self.chat_script)
            .pop_front()
            .expect("UNSCRIPTED FakeGateway::chat_completion")
    }

    fn transcribe_multipart(
        &self,
        _base_url: &str,
        _api_key: Option<&str>,
        _fields: &[(&str, &str)],
        _file_part: (&str, &str, &str, &[u8]),
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        panic!("unexpected transcribe_multipart call in test")
    }

    fn probe_presence(&self, base_url: &str, _timeout: Duration) -> Result<(), PresenceError> {
        lock(&self.probe_calls).push(base_url.to_owned());
        lock(&self.probe_script)
            .pop_front()
            .expect("UNSCRIPTED FakeGateway::probe_presence")
    }
}

fn chat_ok(text: &str) -> Result<Value, AttemptFailure<ProviderReject>> {
    let mut msg = Map::new();
    msg.insert("role".to_owned(), Value::String("assistant".to_owned()));
    msg.insert("content".to_owned(), Value::String(text.to_owned()));
    let mut choice = Map::new();
    choice.insert("message".to_owned(), Value::Object(msg));
    let mut root = Map::new();
    root.insert(
        "choices".to_owned(),
        Value::Array(vec![Value::Object(choice)]),
    );
    Ok(Value::Object(root))
}

#[derive(Default)]
struct FakeClipboard(Mutex<Option<String>>);

impl ClipboardPort for FakeClipboard {
    fn read_safe(&self) -> Option<String> {
        lock(&self.0).clone()
    }

    fn copy(&self, text: &str) -> Result<(), CopyError> {
        *lock(&self.0) = Some(text.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct NoopSleeper;

impl SleeperPort for NoopSleeper {
    fn sleep(&self, _duration: Duration) {}
}

#[derive(Default)]
struct FakeInjector {
    chunks: Mutex<Vec<Vec<InputEvent>>>,
    unicode_phrases: Mutex<Vec<String>>,
}

impl FakeInjector {
    fn unicode_phrases(&self) -> Vec<String> {
        lock(&self.unicode_phrases).clone()
    }

    fn chunks(&self) -> Vec<Vec<InputEvent>> {
        lock(&self.chunks).clone()
    }
}

impl InjectorPort for FakeInjector {
    fn send_input_chunk(&self, events: &[InputEvent]) -> Result<(), InjectionError> {
        lock(&self.chunks).push(events.to_vec());
        let units: Vec<u16> = events
            .iter()
            .filter(|ev| ev.virtual_key == 0 && ev.flags == KEYEVENTF_UNICODE)
            .map(|ev| ev.scan)
            .collect();
        if !units.is_empty() {
            if let Ok(decoded) = String::from_utf16(&units) {
                lock(&self.unicode_phrases).push(decoded);
            }
        }
        Ok(())
    }

    fn send_paste_key(&self) -> Result<(), InjectionError> {
        Ok(())
    }

    fn is_windows(&self) -> bool {
        true
    }
}

struct FakeForeground(AtomicI64);

impl FakeForeground {
    fn new(window: WindowToken) -> Self {
        Self(AtomicI64::new(window as i64))
    }
}

struct SharedFg(Arc<FakeForeground>);

impl ForegroundPort for SharedFg {
    fn foreground(&self) -> Option<WindowToken> {
        let v = self.0 .0.load(Ordering::SeqCst);
        if v <= 0 {
            None
        } else {
            Some(v as WindowToken)
        }
    }
}

struct TyperRig {
    actor: Arc<TyperActor<SharedFg>>,
    injector: Arc<FakeInjector>,
    registry: Arc<SpanRegistry>,
}

fn build_typer_rig(insertion_mode: &str) -> TyperRig {
    let fg = Arc::new(FakeForeground::new(101));
    let clip = Arc::new(FakeClipboard::default());
    let injector = Arc::new(FakeInjector::default());
    let sleeper: Arc<dyn SleeperPort + Send + Sync> = Arc::new(NoopSleeper);
    let registry = Arc::new(SpanRegistry::new());
    let focus_guard = FocusGuard::new(Some(SharedFg(fg)), None, None, None);
    let clock: ActorClock = Arc::new(|| 1_000);
    let deps = TyperActorDeps::new(
        focus_guard,
        clip,
        injector.clone(),
        sleeper,
        Arc::clone(&registry),
        clock,
    )
    .with_insertion_mode(insertion_mode)
    .with_max_gap(MAX_GAP_SUBMISSIONS)
    .with_poll_interval(Duration::from_millis(5));
    TyperRig {
        actor: Arc::new(TyperActor::new(deps)),
        injector,
        registry,
    }
}

struct FakeLiveDecoder {
    decodes: Mutex<VecDeque<Result<Vec<WordSpan>, AsrFailure>>>,
}

impl FakeLiveDecoder {
    fn new(decodes: Vec<Result<Vec<WordSpan>, AsrFailure>>) -> Arc<Self> {
        Arc::new(Self {
            decodes: Mutex::new(decodes.into()),
        })
    }
}

impl LiveDecoderPort for FakeLiveDecoder {
    fn start(&self, _model_id: &str) -> Result<(), AsrFailure> {
        Ok(())
    }

    fn decode_words(&self, samples_16k_mono: &[i16]) -> Result<Vec<WordSpan>, AsrFailure> {
        if samples_16k_mono.is_empty() {
            return Ok(Vec::new());
        }
        lock(&self.decodes).pop_front().unwrap_or(Ok(Vec::new()))
    }

    fn estimated_rtf(&self) -> Option<f64> {
        None
    }
}

struct FakeLiveConnState {
    events: VecDeque<Result<LiveServerEvent, TransportFailure>>,
    phrases: VecDeque<String>,
    closed: bool,
    commit_seq: usize,
}

struct FakeLiveConn {
    state: Mutex<FakeLiveConnState>,
    woken: Condvar,
}

impl FakeLiveConn {
    fn new(phrases: Vec<&str>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeLiveConnState {
                events: VecDeque::new(),
                phrases: phrases.into_iter().map(str::to_owned).collect(),
                closed: false,
                commit_seq: 0,
            }),
            woken: Condvar::new(),
        })
    }
}

struct ArcConn(Arc<FakeLiveConn>);

impl LiveConnection for ArcConn {
    fn send(&self, command: LiveCommand) -> Result<(), TransportFailure> {
        let mut guard = lock(&self.0.state);
        if guard.closed {
            return Err(TransportFailure::Closed);
        }
        if matches!(command, LiveCommand::Commit) {
            guard.commit_seq += 1;
            let item_id = format!("item-{}", guard.commit_seq);
            let phrase = guard.phrases.pop_front().unwrap_or_default();
            guard.events.push_back(Ok(LiveServerEvent::Delta));
            guard.events.push_back(Ok(LiveServerEvent::Committed {
                item_id: item_id.clone(),
            }));
            if !phrase.is_empty() {
                guard.events.push_back(Ok(LiveServerEvent::Final {
                    text: phrase,
                    item_id: Some(item_id),
                }));
            }
            self.0.woken.notify_all();
        }
        Ok(())
    }

    fn recv(&self) -> Result<LiveServerEvent, TransportFailure> {
        let mut guard = lock(&self.0.state);
        loop {
            if let Some(ev) = guard.events.pop_front() {
                return ev;
            }
            if guard.closed {
                return Err(TransportFailure::Closed);
            }
            guard = self
                .0
                .woken
                .wait_timeout(guard, Duration::from_millis(10))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    fn close(&self) {
        lock(&self.0.state).closed = true;
        self.0.woken.notify_all();
    }
}

struct FakeLiveTransport {
    conn: Arc<FakeLiveConn>,
}

impl FakeLiveTransport {
    fn new(phrases: Vec<&str>) -> Arc<Self> {
        Arc::new(Self {
            conn: FakeLiveConn::new(phrases),
        })
    }
}

impl LiveTransportPort for FakeLiveTransport {
    fn probe(&self) -> Result<(), TransportFailure> {
        Ok(())
    }

    fn open(
        &self,
        _endpoint: LiveEndpoint,
        _auth: AuthHeader,
        _timeout_ms: u64,
    ) -> Result<Box<dyn LiveConnection>, TransportFailure> {
        Ok(Box::new(ArcConn(Arc::clone(&self.conn))))
    }
}

fn openai_chunked_view(cleanup_mode: &str) -> Map<String, Value> {
    let mut view = Map::new();
    view.insert(
        "dictation_mode".to_owned(),
        Value::String("chunked".to_owned()),
    );
    view.insert("provider".to_owned(), Value::String("openai".to_owned()));
    view.insert(
        "provider_base_url".to_owned(),
        Value::String("https://api.openai.com/v1".to_owned()),
    );
    view.insert(
        "chunked_engine".to_owned(),
        Value::String("openai".to_owned()),
    );
    view.insert("model".to_owned(), Value::String("gpt-4o-mini".to_owned()));
    view.insert(
        "cleanup_mode".to_owned(),
        Value::String(cleanup_mode.to_owned()),
    );
    view
}

fn openai_keys() -> BTreeMap<String, String> {
    let mut keys = BTreeMap::new();
    keys.insert("openai".to_owned(), "sk-qa-session-sentinel-1".to_owned());
    keys
}

#[test]
fn mode_routing_unknown_returns_false_and_active_prevents_double_start() {
    let capture = FakeCapture::new();
    let gw = FakeGateway::new();
    let ui = FakeUi::new();
    let mut factories = SessionFactories::with_ports(capture.clone(), gw);
    factories.ui = ui.clone();
    let mut session = DictationSession::new(factories);

    for mode in ["", "classic", "unknown"] {
        let mut view = Map::new();
        view.insert("dictation_mode".to_owned(), Value::String(mode.to_owned()));
        assert!(!session.maybe_start(&view, &BTreeMap::new()));
        assert_eq!(session.state(), SessionState::Idle);
        assert!(!session.is_active());
    }
    assert_eq!(capture.start_calls(), 0);

    let mut groq_view = Map::new();
    groq_view.insert(
        "dictation_mode".to_owned(),
        Value::String("chunked".to_owned()),
    );
    groq_view.insert(
        "chunked_engine".to_owned(),
        Value::String("groq-whisper".to_owned()),
    );
    assert!(session.maybe_start(&groq_view, &BTreeMap::new()));
    assert_eq!(session.state(), SessionState::Idle);
    assert!(ui.statuses().iter().any(|(_, kind)| kind == "error"));
    assert!(ui.beeps().contains(&(400, 300)));
    assert_eq!(capture.start_calls(), 0);

    let view = openai_chunked_view("off");
    let keys = openai_keys();
    assert!(session.maybe_start(&view, &keys));
    assert_eq!(session.state(), SessionState::Recording);
    assert!(session.is_active());
    assert_eq!(capture.start_calls(), 1);

    assert!(session.maybe_start(&view, &keys));
    assert_eq!(capture.start_calls(), 1);

    session.request_stop();
    assert!(session.wait_until_idle(Duration::from_secs(5)));
}

#[test]
fn preflight_fails_closed_across_all_modes_and_order_gates() {
    let capture = FakeCapture::new();
    let gw_down = FakeGateway::new();
    gw_down.script_probe(Err(PresenceError));
    let session_ollama = DictationSession::new(SessionFactories::with_ports(
        capture.clone(),
        gw_down.clone(),
    ));
    let mut ollama_view = openai_chunked_view("local-ollama");
    ollama_view.insert(
        "dictation_mode".to_owned(),
        Value::String("local".to_owned()),
    );
    assert_eq!(
        session_ollama.preflight(&ollama_view, &BTreeMap::new()),
        Err(SessionPreflightError::OllamaUnreachable)
    );
    assert_eq!(gw_down.probe_calls(), vec![OLLAMA_BASE_URL.to_owned()]);

    let gw_clean = FakeGateway::new();
    let session_no_local = DictationSession::new(SessionFactories::with_ports(
        capture.clone(),
        gw_clean.clone(),
    ));
    let mut gemini_local_view = Map::new();
    gemini_local_view.insert(
        "dictation_mode".to_owned(),
        Value::String("local".to_owned()),
    );
    gemini_local_view.insert("cleanup_mode".to_owned(), Value::String("cloud".to_owned()));
    gemini_local_view.insert(
        "provider".to_owned(),
        Value::String("google-gemini".to_owned()),
    );
    gemini_local_view.insert("gemini_consent".to_owned(), Value::Bool(false));
    assert_eq!(
        session_no_local.preflight(&gemini_local_view, &BTreeMap::new()),
        Err(SessionPreflightError::ConsentRequired)
    );

    let mut local_off_view = Map::new();
    local_off_view.insert(
        "dictation_mode".to_owned(),
        Value::String("local".to_owned()),
    );
    local_off_view.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
    assert_eq!(
        session_no_local.preflight(&local_off_view, &BTreeMap::new()),
        Err(SessionPreflightError::LocalBackendUnavailable)
    );

    let mut factories_bad_asr = SessionFactories::with_ports(capture.clone(), gw_clean.clone());
    factories_bad_asr.asr = Some(FakeAsr::unavailable());
    let session_bad_asr = DictationSession::new(factories_bad_asr);
    assert_eq!(
        session_bad_asr.preflight(&local_off_view, &BTreeMap::new()),
        Err(SessionPreflightError::LocalBackendUnavailable)
    );

    let mut factories_ready_asr = SessionFactories::with_ports(capture, gw_clean);
    factories_ready_asr.asr = Some(FakeAsr::ready());
    let session_ready_asr = DictationSession::new(factories_ready_asr);
    assert_eq!(
        session_ready_asr.preflight(&local_off_view, &BTreeMap::new()),
        Err(SessionPreflightError::ModelNotDownloaded {
            model_id: "whisper-base".to_owned(),
        })
    );

    let mut groq_view = Map::new();
    groq_view.insert(
        "dictation_mode".to_owned(),
        Value::String("chunked".to_owned()),
    );
    groq_view.insert(
        "chunked_engine".to_owned(),
        Value::String("groq-whisper".to_owned()),
    );
    groq_view.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
    assert!(matches!(
        session_no_local.preflight(&groq_view, &BTreeMap::new()),
        Err(SessionPreflightError::MissingKey(_))
    ));

    let mut gemini_live = Map::new();
    gemini_live.insert(
        "dictation_mode".to_owned(),
        Value::String("live".to_owned()),
    );
    gemini_live.insert(
        "live_engine".to_owned(),
        Value::String("gemini-live".to_owned()),
    );
    gemini_live.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
    assert_eq!(
        session_no_local.preflight(&gemini_live, &BTreeMap::new()),
        Err(SessionPreflightError::ConsentRequired)
    );
    gemini_live.insert("gemini_consent".to_owned(), Value::Bool(true));
    assert!(matches!(
        session_no_local.preflight(&gemini_live, &BTreeMap::new()),
        Err(SessionPreflightError::MissingKey(_))
    ));
    let mut keys = BTreeMap::new();
    keys.insert("google-gemini".to_owned(), "gk-test".to_owned());
    assert_eq!(
        session_no_local.preflight(&gemini_live, &keys),
        Err(SessionPreflightError::TransportUnavailable)
    );

    let mut local_live = Map::new();
    local_live.insert(
        "dictation_mode".to_owned(),
        Value::String("live".to_owned()),
    );
    local_live.insert("live_engine".to_owned(), Value::String("local".to_owned()));
    local_live.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
    assert_eq!(
        session_no_local.preflight(&local_live, &BTreeMap::new()),
        Err(SessionPreflightError::LocalBackendUnavailable)
    );

    // 8) Additional fail-closed variants: InvalidCustomChunkedEngine, MissingProviderConfig,
    //    UnsupportedLiveEngine, and OpenAI Realtime missing key / transport.
    let mut bad_custom = openai_chunked_view("off");
    bad_custom.insert(
        "chunked_engine".to_owned(),
        Value::String("custom".to_owned()),
    );
    assert_eq!(
        session_no_local.preflight(&bad_custom, &openai_keys()),
        Err(SessionPreflightError::InvalidCustomChunkedEngine)
    );

    let mut missing_cfg = openai_chunked_view("cloud");
    missing_cfg.insert("model".to_owned(), Value::String(String::new()));
    assert_eq!(
        session_no_local.preflight(&missing_cfg, &openai_keys()),
        Err(SessionPreflightError::MissingProviderConfig)
    );

    let mut unsupported_live = Map::new();
    unsupported_live.insert(
        "dictation_mode".to_owned(),
        Value::String("live".to_owned()),
    );
    unsupported_live.insert(
        "live_engine".to_owned(),
        Value::String("bogus-live".to_owned()),
    );
    unsupported_live.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
    assert_eq!(
        session_no_local.preflight(&unsupported_live, &BTreeMap::new()),
        Err(SessionPreflightError::UnsupportedLiveEngine)
    );

    let mut oai_live = Map::new();
    oai_live.insert(
        "dictation_mode".to_owned(),
        Value::String("live".to_owned()),
    );
    oai_live.insert(
        "live_engine".to_owned(),
        Value::String("openai-realtime".to_owned()),
    );
    oai_live.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
    assert!(matches!(
        session_no_local.preflight(&oai_live, &BTreeMap::new()),
        Err(SessionPreflightError::MissingKey(_))
    ));
    assert_eq!(
        session_no_local.preflight(&oai_live, &openai_keys()),
        Err(SessionPreflightError::TransportUnavailable)
    );
}

#[test]
fn chunked_two_workers_out_of_order_completion_emits_strict_order_and_polishes() {
    let capture = FakeCapture::new();
    let gw = FakeGateway::new();
    let typer_rig = build_typer_rig(REPLACE_EXPERIMENTAL);
    let actor_for_factory = Arc::clone(&typer_rig.actor);

    // Segment 1 audio signature (4 windows of 0x02) completes BEFORE Segment 0 (0x01).
    let seg1_wav = pcm16_to_wav_bytes(&vec![0x02_u8; 4 * WINDOW_BYTES], PCM_SAMPLE_RATE_HZ);
    let seg1_b64 = base64_encode(&seg1_wav);
    let gate_state = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_clone = Arc::clone(&gate_state);
    gw.set_chat_handler(Arc::new(move |_url, payload| {
        let rendered = payload.to_string();
        if rendered.contains(&seg1_b64) {
            let (flag, cond) = &*gate_clone;
            *lock(flag) = true;
            cond.notify_all();
            return chat_ok("second");
        }
        if rendered.contains("first second") {
            return chat_ok("polished all");
        }
        // Segment 0 worker waits until Segment 1 worker already finished.
        let (flag, cond) = &*gate_clone;
        let mut guard = lock(flag);
        while !*guard {
            let (next_g, timeout_res) = cond
                .wait_timeout(guard, Duration::from_secs(3))
                .unwrap_or_else(|p| p.into_inner());
            guard = next_g;
            if timeout_res.timed_out() && !*guard {
                panic!("timed out waiting for second chunked worker");
            }
        }
        chat_ok("first")
    }));

    // 14 windows: 4 speech (seg0) + 3 silence + 4 speech (seg1) + 3 silence.
    let scores = vec![
        0.9, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0, 0.9, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0,
    ];
    let mut factories = SessionFactories::with_ports(capture.clone(), gw);
    factories.clock = Arc::new(|| 1_000);
    factories.vad_config = VadConfig {
        onset_windows: 2,
        pause_windows: 3,
        ..VadConfig::default()
    };
    factories.vad_scorer_factory = Some(Box::new(move |_| {
        Box::new(ScriptedVadScorer::new(scores.clone()))
    }));
    factories.typer_factory = Some(Box::new(move |_| {
        Arc::clone(&actor_for_factory) as Arc<dyn SessionTyperPort>
    }));

    let mut session = DictationSession::new(factories);
    let view = openai_chunked_view("off");
    let keys = openai_keys();
    assert!(session.maybe_start(&view, &keys));

    for _ in 0..4 {
        capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
    }
    for _ in 0..3 {
        capture.push_block(vec![0x00_u8; WINDOW_BYTES]);
    }
    for _ in 0..4 {
        capture.push_block(vec![0x02_u8; WINDOW_BYTES]);
    }
    for _ in 0..3 {
        capture.push_block(vec![0x00_u8; WINDOW_BYTES]);
    }

    session.request_stop();
    assert!(session.wait_until_idle(Duration::from_secs(5)));
    assert_eq!(session.state(), SessionState::Idle);

    // Strict segment_seq / contiguous emission_seq = 0, 1 despite out-of-order completion.
    let emissions = session.emissions();
    assert_eq!(emissions.len(), 2);
    assert_eq!(emissions[0].text, "first");
    assert_eq!(emissions[0].segment_seq, 0);
    assert_eq!(emissions[0].emission_seq, 0);
    assert_eq!(emissions[1].text, "second");
    assert_eq!(emissions[1].segment_seq, 1);
    assert_eq!(emissions[1].emission_seq, 1);
    assert_eq!(
        typer_rig.injector.unicode_phrases(),
        vec!["first", "second"]
    );

    // Both workers charged the ONE shared SharedQuotaGate.
    let quota = session.quota_snapshot();
    let chat_row = quota
        .iter()
        .find(|(id, _)| id == "chat:openai")
        .expect("chat:openai quota row present");
    assert!(chat_row
        .1
        .iter()
        .any(|(win, used, _, _)| win == "day" && *used == 2));
    assert!(chat_row
        .1
        .iter()
        .any(|(win, used, _, _)| win == "minute" && *used == 2));

    // Polish last dictation over the surviving TyperActor + SpanRegistry (replace-experimental).
    let mut polish_view = openai_chunked_view("cloud");
    polish_view.insert(
        "polish_mode".to_owned(),
        Value::String(REPLACE_EXPERIMENTAL.to_owned()),
    );
    let outcome = session
        .polish_last_dictation(&polish_view, &keys, true)
        .expect("last_dictation and surviving typer present")
        .expect("polish succeeds");
    assert_eq!(outcome, PolishOutcome::Replace);
    assert_eq!(
        typer_rig.injector.unicode_phrases(),
        vec!["first", "second", "polished all"]
    );
    assert!(typer_rig.registry.latest_valid_default(1_000).is_none());
}

#[test]
fn local_session_off_and_stage2_failure_never_emits_raw_transcript() {
    let store = TempModelStore::with_base_model("local");

    // HN-RS23-07 Design A: the local default path is fail-closed without a
    // verified store, so the behavioral halves below wire the fake store
    // (same pattern as `with_verified_store_starts_local_session_*`). The
    // fail-closed unwired seam has its own dedicated test.
    let verified_ggml_path = store.root.join("verified-cache").join("ggml-base.bin");
    fs::create_dir_all(verified_ggml_path.parent().expect("verified-cache parent"))
        .expect("create verified-cache dir");
    fs::write(&verified_ggml_path, b"verified-ggml-payload").expect("write verified ggml");
    let verified_store = FakeVerifiedStore::returning(Ok(verified_ggml_path));

    // 1) Local + cleanup off emits via AsrEnginePort fake.
    {
        let capture = FakeCapture::new();
        let gw = FakeGateway::new();
        let asr = FakeAsr::ready();
        asr.script_transcript(Ok("local verified phrase".to_owned()));
        let typer_rig = build_typer_rig("insert");
        let actor_for_factory = Arc::clone(&typer_rig.actor);

        let mut factories = SessionFactories::with_ports(capture.clone(), gw.clone())
            .with_verified_store(verified_store.clone(), rust_default_manifest());
        factories.asr = Some(asr);
        factories.vad_config = VadConfig {
            onset_windows: 2,
            pause_windows: 3,
            ..VadConfig::default()
        };
        let scores = vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0];
        factories.vad_scorer_factory = Some(Box::new(move |_| {
            Box::new(ScriptedVadScorer::new(scores.clone()))
        }));
        factories.typer_factory = Some(Box::new(move |_| {
            Arc::clone(&actor_for_factory) as Arc<dyn SessionTyperPort>
        }));

        let mut view = Map::new();
        view.insert(
            "dictation_mode".to_owned(),
            Value::String("local".to_owned()),
        );
        view.insert("model_size".to_owned(), Value::String("fast".to_owned()));
        view.insert(
            "model_store_dir".to_owned(),
            Value::String(store.path_str()),
        );
        view.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
        let mut models = Map::new();
        models.insert("whisper-base".to_owned(), Value::String("ready".to_owned()));
        view.insert("local_models".to_owned(), Value::Object(models));

        let mut session = DictationSession::new(factories);
        assert!(session.maybe_start(&view, &BTreeMap::new()));
        for _ in 0..6 {
            capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
        }
        session.request_stop();
        assert!(session.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(session.emissions().len(), 1);
        assert_eq!(session.emissions()[0].text, "local verified phrase");
        assert_eq!(
            typer_rig.injector.unicode_phrases(),
            vec!["local verified phrase"]
        );
        assert_eq!(gw.chat_count(), 0);
    }

    // 2) Local + cleanup cloud stage-2 failure dispatches unit_error and NEVER emits raw transcript.
    {
        let capture = FakeCapture::new();
        let gw = FakeGateway::new();
        gw.script_chat(Err(AttemptFailure::Transport(ProviderReject::Timeout)));
        let asr = FakeAsr::ready();
        asr.script_transcript(Ok("RAW_MUST_NEVER_LEAK".to_owned()));
        let typer_rig = build_typer_rig("insert");
        let actor_for_factory = Arc::clone(&typer_rig.actor);

        let mut factories = SessionFactories::with_ports(capture.clone(), gw)
            .with_verified_store(verified_store.clone(), rust_default_manifest());
        factories.asr = Some(asr);
        factories.vad_config = VadConfig {
            onset_windows: 2,
            pause_windows: 3,
            ..VadConfig::default()
        };
        let scores = vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0];
        factories.vad_scorer_factory = Some(Box::new(move |_| {
            Box::new(ScriptedVadScorer::new(scores.clone()))
        }));
        factories.typer_factory = Some(Box::new(move |_| {
            Arc::clone(&actor_for_factory) as Arc<dyn SessionTyperPort>
        }));

        let mut view = Map::new();
        view.insert(
            "dictation_mode".to_owned(),
            Value::String("local".to_owned()),
        );
        view.insert("model_size".to_owned(), Value::String("fast".to_owned()));
        view.insert(
            "model_store_dir".to_owned(),
            Value::String(store.path_str()),
        );
        view.insert("cleanup_mode".to_owned(), Value::String("cloud".to_owned()));
        view.insert("provider".to_owned(), Value::String("openai".to_owned()));
        view.insert(
            "provider_base_url".to_owned(),
            Value::String("https://api.openai.com/v1".to_owned()),
        );
        view.insert("model".to_owned(), Value::String("gpt-4o-mini".to_owned()));
        let mut models = Map::new();
        models.insert("whisper-base".to_owned(), Value::String("ready".to_owned()));
        view.insert("local_models".to_owned(), Value::Object(models));

        let mut session = DictationSession::new(factories);
        assert!(session.maybe_start(&view, &openai_keys()));
        for _ in 0..6 {
            capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
        }
        session.request_stop();
        assert!(session.wait_until_idle(Duration::from_secs(5)));
        assert!(session.emissions().is_empty());
        assert!(typer_rig.injector.unicode_phrases().is_empty());
        assert!(session
            .notices()
            .iter()
            .any(|n| n.kind == "unit_error" && !n.detail.contains("RAW_MUST_NEVER_LEAK")));
        assert_eq!(session.segments()[0].status, SegmentStatus::Failed);
        assert_eq!(session.segments()[0].error_kind, "LocalError");
    }
}

#[test]
fn live_local_and_cloud_confirm_only_vad_flush_and_quota_settle() {
    // Part A: Local live (FakeLiveDecoder + LiveLocalEngine) settles nothing.
    {
        let capture = FakeCapture::new();
        let gw = FakeGateway::new();
        let decoder = FakeLiveDecoder::new(vec![
            Ok(vec![WordSpan {
                start_ms: 0,
                end_ms: 100,
                text: "alpha".to_owned(),
            }]),
            Ok(vec![WordSpan {
                start_ms: 0,
                end_ms: 100,
                text: "beta".to_owned(),
            }]),
        ]);
        let typer_rig = build_typer_rig("insert");
        let actor_for_factory = Arc::clone(&typer_rig.actor);

        let mut factories = SessionFactories::with_ports(capture.clone(), gw);
        factories.live_decoder = Some(decoder);
        factories.vad_config = VadConfig {
            onset_windows: 2,
            pause_windows: 3,
            ..VadConfig::default()
        };
        let scores = vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0, 0.9, 0.9];
        factories.vad_scorer_factory = Some(Box::new(move |_| {
            Box::new(ScriptedVadScorer::new(scores.clone()))
        }));
        factories.typer_factory = Some(Box::new(move |_| {
            Arc::clone(&actor_for_factory) as Arc<dyn SessionTyperPort>
        }));

        let mut view = Map::new();
        view.insert(
            "dictation_mode".to_owned(),
            Value::String("live".to_owned()),
        );
        view.insert("live_engine".to_owned(), Value::String("local".to_owned()));
        view.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
        let mut models = Map::new();
        models.insert("whisper-base".to_owned(), Value::String("ready".to_owned()));
        view.insert("local_models".to_owned(), Value::Object(models));

        let mut session = DictationSession::new(factories);
        assert!(session.maybe_start(&view, &BTreeMap::new()));
        for _ in 0..8 {
            capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
        }
        session.request_stop();
        assert!(session.wait_until_idle(Duration::from_secs(5)));

        let emissions = session.emissions();
        assert_eq!(emissions.len(), 2);
        assert_eq!(emissions[0].text, "alpha");
        assert_eq!(emissions[0].emission_seq, 0);
        assert_eq!(emissions[1].text, "beta");
        assert_eq!(emissions[1].emission_seq, 1);
        assert_eq!(typer_rig.injector.unicode_phrases(), vec!["alpha", "beta"]);

        let quota = session.quota_snapshot();
        let local_row = quota
            .iter()
            .find(|(id, _)| id == "local")
            .expect("local row");
        assert!(local_row.1.iter().all(|(_, used, _, _)| *used == 0));
    }

    // Part B: Cloud live (FakeLiveTransport + LiveCloudEngine) confirm-only + quota settled once.
    {
        let capture = FakeCapture::new();
        let gw = FakeGateway::new();
        let transport = FakeLiveTransport::new(vec!["cloud-confirmed"]);
        let typer_rig = build_typer_rig("insert");
        let actor_for_factory = Arc::clone(&typer_rig.actor);

        let mut factories = SessionFactories::with_ports(capture.clone(), gw);
        factories.live_transport = Some(transport);
        factories.clock = Arc::new(|| 5_000);
        factories.vad_config = VadConfig {
            onset_windows: 2,
            pause_windows: 3,
            ..VadConfig::default()
        };
        let scores = vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0];
        factories.vad_scorer_factory = Some(Box::new(move |_| {
            Box::new(ScriptedVadScorer::new(scores.clone()))
        }));
        factories.typer_factory = Some(Box::new(move |_| {
            Arc::clone(&actor_for_factory) as Arc<dyn SessionTyperPort>
        }));

        let mut view = Map::new();
        view.insert(
            "dictation_mode".to_owned(),
            Value::String("live".to_owned()),
        );
        view.insert(
            "live_engine".to_owned(),
            Value::String("openai-realtime".to_owned()),
        );
        view.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
        let mut limits = Map::new();
        limits.insert("openai-realtime.minute".to_owned(), Value::Number(5.into()));
        view.insert("quota_limits".to_owned(), Value::Object(limits));

        let mut session = DictationSession::new(factories);
        assert!(session.maybe_start(&view, &openai_keys()));
        for _ in 0..6 {
            capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
        }
        session.request_stop();
        assert!(session.wait_until_idle(Duration::from_secs(5)));

        let emissions = session.emissions();
        assert_eq!(emissions.len(), 1);
        assert_eq!(emissions[0].text, "cloud-confirmed");
        assert!(emissions[0].is_final);
        assert_eq!(
            typer_rig.injector.unicode_phrases(),
            vec!["cloud-confirmed"]
        );

        assert_eq!(session.quota_remaining("openai-realtime"), 4);
        let snap = session.quota_snapshot();
        let row = snap
            .iter()
            .find(|(id, _)| id == "openai-realtime")
            .expect("openai-realtime quota row");
        assert!(row
            .1
            .iter()
            .any(|(win, used, _, _)| win == "minute" && *used == 1));
    }
}

#[test]
fn chunked_quota_exhaustion_surfaces_exact_offering_and_never_fails_over() {
    let capture = FakeCapture::new();
    let gw = FakeGateway::new();
    gw.script_chat(chat_ok("only-first"));
    let asr = FakeAsr::ready();

    let scores = vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0];
    let mut factories = SessionFactories::with_ports(capture.clone(), gw.clone());
    factories.asr = Some(Arc::clone(&asr) as Arc<dyn AsrEnginePort + Send + Sync>);
    factories.vad_config = VadConfig {
        onset_windows: 2,
        pause_windows: 3,
        ..VadConfig::default()
    };
    factories.vad_scorer_factory = Some(Box::new(move |_| {
        Box::new(ScriptedVadScorer::new(scores.clone()))
    }));

    let mut view = openai_chunked_view("off");
    let mut limits = Map::new();
    limits.insert("chat:openai.day".to_owned(), Value::Number(1.into()));
    view.insert("quota_limits".to_owned(), Value::Object(limits));

    let mut session = DictationSession::new(factories);
    assert!(session.maybe_start(&view, &openai_keys()));
    for _ in 0..6 {
        capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
    }
    // Deterministically ensure segment 0 consumes the 1-unit budget before segment 1 queues.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while gw.chat_count() < 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(gw.chat_count(), 1, "segment 0 must dispatch first");
    for _ in 0..6 {
        capture.push_block(vec![0x02_u8; WINDOW_BYTES]);
    }
    session.request_stop();
    assert!(session.wait_until_idle(Duration::from_secs(5)));

    assert_eq!(gw.chat_count(), 1, "second unit refused BEFORE gateway");
    assert_eq!(
        asr.transcribe_count(),
        0,
        "quota exhaustion must NEVER fail over to local"
    );
    let emissions = session.emissions();
    assert_eq!(emissions.len(), 1);
    assert_eq!(emissions[0].text, "only-first");

    let notices = session.notices();
    let quota_notice = notices
        .iter()
        .find(|n| n.kind == "quota_exhausted")
        .expect("quota_exhausted notice surfaced");
    assert_eq!(quota_notice.engine_id, "chat:openai");
    assert_eq!(quota_notice.options, QUOTA_OFFERING_OPTIONS);

    let segments = session.segments();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].status, SegmentStatus::Confirmed);
    assert_eq!(segments[1].status, SegmentStatus::Failed);
    assert_eq!(segments[1].error_kind, "LLMQuotaError");
}

#[test]
fn m2_abort_all_freezes_typer_clears_pending_returns_idle_and_settles_live_quota() {
    // Part A: Chunked abort_all freezes typer, clears results, returns Idle, zero post-abort emits.
    {
        struct BlockingEngine {
            entered: Arc<(Mutex<bool>, Condvar)>,
            released: Arc<AtomicBool>,
        }

        impl SessionSegmentEngine for BlockingEngine {
            fn process(
                &mut self,
                _segment: &SegmentIn,
            ) -> Result<Vec<EmissionOut>, SessionEngineError> {
                {
                    let (flag, cond) = &*self.entered;
                    *lock(flag) = true;
                    cond.notify_all();
                }
                while !self.released.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(vec![EmissionOut {
                    text: "late-after-abort".to_owned(),
                    segment_seq: 0,
                    emission_seq: -1,
                    kind: EmissionKind::Phrase,
                    replaces_seq: -1,
                    is_final: true,
                    words: Vec::new(),
                }])
            }

            fn close(&mut self) {}
        }

        let capture = FakeCapture::new();
        let released = Arc::new(AtomicBool::new(false));
        let release_on_stop = Arc::clone(&released);
        capture.set_on_stop(Arc::new(move || {
            release_on_stop.store(true, Ordering::SeqCst);
        }));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_clone = Arc::clone(&entered);

        let gw = FakeGateway::new();
        let ui = FakeUi::new();
        let typer_rig = build_typer_rig("insert");
        let actor_for_factory = Arc::clone(&typer_rig.actor);

        let mut factories = SessionFactories::with_ports(capture.clone(), gw);
        factories.ui = ui.clone();
        factories.join_timeout = Duration::from_secs(2);
        factories.vad_config = VadConfig {
            onset_windows: 2,
            pause_windows: 3,
            ..VadConfig::default()
        };
        let scores = vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0];
        factories.vad_scorer_factory = Some(Box::new(move |_| {
            Box::new(ScriptedVadScorer::new(scores.clone()))
        }));
        factories.typer_factory = Some(Box::new(move |_| {
            Arc::clone(&actor_for_factory) as Arc<dyn SessionTyperPort>
        }));
        factories.segment_engine_factory = Some(Box::new(move |_, _| {
            vec![Box::new(BlockingEngine {
                entered: Arc::clone(&entered_clone),
                released: Arc::clone(&released),
            })]
        }));

        let mut session = DictationSession::new(factories);
        let view = openai_chunked_view("off");
        assert!(session.maybe_start(&view, &openai_keys()));
        for _ in 0..6 {
            capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
        }

        {
            let (flag, cond) = &*entered;
            let mut guard = lock(flag);
            while !*guard {
                let (next_g, timeout_res) = cond
                    .wait_timeout(guard, Duration::from_secs(3))
                    .unwrap_or_else(|p| p.into_inner());
                guard = next_g;
                if timeout_res.timed_out() && !*guard {
                    panic!("worker never entered BlockingEngine::process");
                }
            }
        }

        session.abort_all("user_cancel");
        assert_eq!(session.state(), SessionState::Idle);
        assert!(!session.is_active());
        assert!(session.emissions().is_empty());
        assert!(typer_rig.injector.chunks().is_empty());
        assert!(typer_rig.injector.unicode_phrases().is_empty());
        assert!(ui.hide_count() >= 1);
        assert!(ui.finished_count() >= 1);
        assert!(capture.stop_calls() >= 1);
    }

    // Part B: Cloud live abort_all settles cloud-live quota once and returns Idle.
    {
        let capture = FakeCapture::new();
        let gw = FakeGateway::new();
        let transport = FakeLiveTransport::new(vec!["ignored"]);
        let mut factories = SessionFactories::with_ports(capture.clone(), gw);
        factories.live_transport = Some(transport);
        factories.clock = Arc::new(|| 2_000);
        factories.join_timeout = Duration::from_secs(2);

        let mut view = Map::new();
        view.insert(
            "dictation_mode".to_owned(),
            Value::String("live".to_owned()),
        );
        view.insert(
            "live_engine".to_owned(),
            Value::String("openai-realtime".to_owned()),
        );
        view.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
        let mut limits = Map::new();
        limits.insert("openai-realtime.minute".to_owned(), Value::Number(3.into()));
        view.insert("quota_limits".to_owned(), Value::Object(limits));

        let mut session = DictationSession::new(factories);
        assert!(session.maybe_start(&view, &openai_keys()));
        capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
        session.abort_all("quit");

        assert_eq!(session.state(), SessionState::Idle);
        assert!(session.emissions().is_empty());
        assert_eq!(session.quota_remaining("openai-realtime"), 2);
    }
}

#[test]
fn ring_overflow_and_block_queue_saturation_never_lose_audio_silently() {
    // 1) BlockQueue drop-newest counts dropped_blocks and drains tail before EndOfStream.
    let bq = BlockQueue::new(2);
    assert!(bq.offer(vec![1]));
    assert!(bq.offer(vec![2]));
    assert!(!bq.offer(vec![3]));
    assert!(!bq.offer(vec![4]));
    assert_eq!(bq.dropped_blocks(), 2);
    bq.close();
    assert!(bq.is_closed());
    assert_eq!(
        bq.take(Duration::from_millis(10)),
        BlockTake::Block(vec![1])
    );
    assert_eq!(
        bq.take(Duration::from_millis(10)),
        BlockTake::Block(vec![2])
    );
    assert_eq!(bq.take(Duration::from_millis(10)), BlockTake::EndOfStream);

    // 2) SegmentQueue bounded backpressure timeout returns false cleanly.
    let sq = SegmentQueue::new(1);
    let aborted = AtomicBool::new(false);
    let dummy_seg = SegmentIn {
        segment_seq: 0,
        pcm16: vec![0_u8; 4],
        speech_start_s: 0.0,
        speech_end_s: 0.1,
        audio_seconds: 0.1,
    };
    assert!(sq.push_timeout(dummy_seg.clone(), Duration::from_millis(20), &aborted));
    assert!(!sq.push_timeout(dummy_seg, Duration::from_millis(15), &aborted));
    assert!(matches!(
        sq.pop_timeout(Duration::from_millis(10), &aborted),
        SegmentTake::Item(_)
    ));

    // 3) DictationSession: preloaded > BLOCK_QUEUE_MAX blocks saturate BlockQueue
    //    AND small ring_cap_bytes triggers PcmRing overflow -> queue_overflow notice.
    let capture = FakeCapture::new();
    let over_cap = (0..(BLOCK_QUEUE_MAX + 4))
        .map(|_| vec![0x01_u8; WINDOW_BYTES])
        .collect();
    capture.preload_on_start(over_cap);

    let gw = FakeGateway::new();
    let mut factories = SessionFactories::with_ports(capture, gw);
    factories.ring_cap_bytes = 2_048;
    let mut session = DictationSession::new(factories);
    let view = openai_chunked_view("off");

    assert!(session.maybe_start(&view, &openai_keys()));
    assert!(
        session.dropped_blocks() >= 4,
        "BlockQueue saturation must count dropped_blocks (got {})",
        session.dropped_blocks()
    );
    session.request_stop();
    assert!(session.wait_until_idle(Duration::from_secs(5)));

    let notices = session.notices();
    assert!(
        notices.iter().any(|n| n.kind == "queue_overflow"),
        "ring overflow must surface queue_overflow notice, got {notices:?}"
    );
}

struct FakeVerifiedStore {
    outcome: Result<PathBuf, ModelVerifyError>,
    ggml_calls: AtomicUsize,
    recorded_ids: Mutex<Vec<String>>,
}

impl FakeVerifiedStore {
    fn returning(outcome: Result<PathBuf, ModelVerifyError>) -> Arc<Self> {
        Arc::new(Self {
            outcome,
            ggml_calls: AtomicUsize::new(0),
            recorded_ids: Mutex::new(Vec::new()),
        })
    }

    fn ggml_calls(&self) -> usize {
        self.ggml_calls.load(Ordering::SeqCst)
    }

    fn recorded_ids(&self) -> Vec<String> {
        lock(&self.recorded_ids).clone()
    }
}

impl VerifiedModelStorePort for FakeVerifiedStore {
    fn verify_file(
        &self,
        _path: &Path,
        _expected_sha256: &str,
        _expected_size: u64,
    ) -> Result<(), ModelVerifyError> {
        panic!("unexpected verify_file call in DictationSession test")
    }

    fn locate_verified_ggml(
        &self,
        _store_dir: &Path,
        _manifest: &ModelManifest,
        model_id: &str,
    ) -> Result<PathBuf, ModelVerifyError> {
        self.ggml_calls.fetch_add(1, Ordering::SeqCst);
        lock(&self.recorded_ids).push(model_id.to_owned());
        self.outcome.clone()
    }

    fn locate_verified_silero(
        &self,
        _store_dir: &Path,
        _manifest: &ModelManifest,
    ) -> Result<PathBuf, ModelVerifyError> {
        panic!("unexpected locate_verified_silero call in DictationSession test")
    }
}

fn local_ready_view(store_dir: &str) -> Map<String, Value> {
    let mut view = Map::new();
    view.insert(
        "dictation_mode".to_owned(),
        Value::String("local".to_owned()),
    );
    view.insert("model_size".to_owned(), Value::String("fast".to_owned()));
    view.insert(
        "model_store_dir".to_owned(),
        Value::String(store_dir.to_owned()),
    );
    view.insert("cleanup_mode".to_owned(), Value::String("off".to_owned()));
    let mut models = Map::new();
    models.insert("whisper-base".to_owned(), Value::String("ready".to_owned()));
    view.insert("local_models".to_owned(), Value::Object(models));
    view
}

#[test]
fn with_verified_store_starts_local_session_processes_audio_and_emits_phrase() {
    let store_dir = TempModelStore::with_base_model("verified-ok");
    let verified_ggml_path = store_dir.root.join("verified-cache").join("ggml-base.bin");
    fs::create_dir_all(verified_ggml_path.parent().expect("parent")).expect("create verified dir");
    fs::write(&verified_ggml_path, b"verified-ggml-payload").expect("write verified ggml");

    let capture = FakeCapture::new();
    let gw = FakeGateway::new();
    let ui = FakeUi::new();
    let asr = FakeAsr::ready();
    asr.script_transcript(Ok("  verified store phrase  ".to_owned()));
    let verified_store = FakeVerifiedStore::returning(Ok(verified_ggml_path.clone()));
    let typer_rig = build_typer_rig("insert");
    let actor_for_factory = Arc::clone(&typer_rig.actor);

    let mut factories = SessionFactories::with_ports(capture.clone(), gw.clone())
        .with_verified_store(verified_store.clone(), rust_default_manifest());
    factories.asr = Some(asr.clone());
    factories.ui = ui;
    factories.vad_config = VadConfig {
        onset_windows: 2,
        pause_windows: 3,
        ..VadConfig::default()
    };
    let scores = vec![0.9, 0.9, 0.9, 0.0, 0.0, 0.0];
    factories.vad_scorer_factory = Some(Box::new(move |_| {
        Box::new(ScriptedVadScorer::new(scores.clone()))
    }));
    factories.typer_factory = Some(Box::new(move |_| {
        Arc::clone(&actor_for_factory) as Arc<dyn SessionTyperPort>
    }));

    let view = local_ready_view(&store_dir.path_str());
    let mut session = DictationSession::new(factories);
    assert!(session.maybe_start(&view, &BTreeMap::new()));
    assert_eq!(session.state(), SessionState::Recording);
    assert_eq!(capture.start_calls(), 1);

    for _ in 0..6 {
        capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
    }
    session.request_stop();
    assert!(session.wait_until_idle(Duration::from_secs(5)));
    assert_eq!(session.state(), SessionState::Idle);

    assert!(
        verified_store.ggml_calls() >= 2,
        "verified store must gate both pre-arming and worker startup, got {}",
        verified_store.ggml_calls()
    );
    assert!(verified_store
        .recorded_ids()
        .iter()
        .all(|id| id == "whisper-base"));
    assert_eq!(asr.transcribe_count(), 1);
    assert_eq!(asr.model_paths(), vec![verified_ggml_path]);
    assert_eq!(gw.chat_count(), 0);

    let emissions = session.emissions();
    assert_eq!(emissions.len(), 1);
    assert_eq!(emissions[0].kind, EmissionKind::Phrase);
    assert!(emissions[0].is_final);
    assert_eq!(emissions[0].text, "verified store phrase");
    assert_eq!(
        typer_rig.injector.unicode_phrases(),
        vec!["verified store phrase"]
    );
}

#[test]
fn with_verified_store_fails_closed_before_arming_capture_on_verify_errors() {
    for verify_err in [
        ModelVerifyError::DigestMismatch,
        ModelVerifyError::UnsupportedFormat,
    ] {
        // Unverified ggml-base.bin exists on disk to prove HN-RS23-04 never
        // bypasses VerifiedModelStorePort back to unverified path discovery.
        let store_dir = TempModelStore::with_base_model("verified-fail");
        let capture = FakeCapture::new();
        let gw = FakeGateway::new();
        let ui = FakeUi::new();
        let asr = FakeAsr::ready();
        let verified_store = FakeVerifiedStore::returning(Err(verify_err));

        let mut factories = SessionFactories::with_ports(capture.clone(), gw)
            .with_verified_store(verified_store.clone(), rust_default_manifest());
        factories.asr = Some(asr.clone());
        factories.ui = ui.clone();

        let view = local_ready_view(&store_dir.path_str());
        let mut session = DictationSession::new(factories);
        assert!(session.maybe_start(&view, &BTreeMap::new()));

        assert_eq!(
            capture.start_calls(),
            0,
            "capture must NOT arm on {verify_err:?}"
        );
        assert_eq!(session.state(), SessionState::Idle);
        assert!(!session.is_active());
        assert_eq!(asr.transcribe_count(), 0);
        assert!(session.emissions().is_empty());
        assert_eq!(verified_store.ggml_calls(), 1);

        let statuses = ui.statuses();
        assert!(
            statuses
                .iter()
                .any(|(msg, state)| state == "error" && !msg.trim().is_empty()),
            "error UI status must be emitted on {verify_err:?}, got {statuses:?}"
        );
        for (msg, _) in &statuses {
            assert!(
                !msg.contains(&store_dir.path_str()),
                "UI status leaked store path on {verify_err:?}: {msg:?}"
            );
        }
        assert!(ui.beeps().contains(&(400, 300)));
    }
}

// ---------------- HN-RS23-07 Design A — fail-closed seam (proposal §4) --------

#[test]
fn local_default_path_without_verified_store_fails_closed_before_capturing() {
    let store = TempModelStore::with_base_model("no-verified-wiring");
    let capture = FakeCapture::new();
    let gw = FakeGateway::new();
    let ui = FakeUi::new();
    let asr = FakeAsr::ready();

    let mut factories = SessionFactories::with_ports(capture.clone(), gw);
    factories.asr = Some(asr.clone());
    factories.ui = ui.clone();

    let view = local_ready_view(&store.path_str());

    // (1) TYPED seam: `build_segment_runners` refuses the local branch BEFORE
    // any engine construction with the exact Design A preflight variant — not
    // a generic failure, and not a silent `LocalEngine::new` fallback.
    let snapshot = build_session_config(&view, "sess-qa-unwired", 0, BTreeMap::new());
    let quota: SharedQuotaGate = Arc::new(Mutex::new(QuotaGate::for_session(
        snapshot.dictation_mode.clone(),
        &snapshot.quota_limits,
        Arc::new(|| 0_i64),
    )));
    let typed = factories
        .build_segment_runners("local", &snapshot, &quota)
        .err()
        .expect("the local branch must fail closed without a verified store");
    assert_eq!(
        typed,
        SessionStartError::Preflight(SessionPreflightError::VerifiedModelStoreRequired)
    );

    // (2) END-TO-END: `maybe_start` surfaces the typed verdict through the UI
    // status line (D11-safe message) and NEVER arms the recorder.
    let mut session = DictationSession::new(factories);
    assert!(session.maybe_start(&view, &BTreeMap::new()));
    assert_eq!(
        capture.start_calls(),
        0,
        "capture must never arm without verified-store wiring"
    );
    assert_eq!(session.state(), SessionState::Idle);
    assert!(!session.is_active());
    assert_eq!(asr.transcribe_count(), 0, "no ASR call may happen unwired");
    assert!(session.emissions().is_empty());
    let statuses = ui.statuses();
    assert!(
        statuses.iter().any(|(msg, state)| state == "error"
            && msg.contains("local models require verified store wiring")),
        "the typed preflight verdict must reach the status line, got {statuses:?}"
    );
    assert!(ui.beeps().contains(&(400, 300)));
}
