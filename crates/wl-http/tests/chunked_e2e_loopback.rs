//! Phase 23-Chunked — end-to-end loopback integration suite (`qa-test-assurance`).
//!
//! QA-owned test-only file: edits no production code, no governance, and no
//! dependency manifests. Strictly binds `std::net::TcpListener::bind(("127.0.0.1", 0))`
//! ONLY (IP literal only, zero DNS, zero external hosts), with fast watchdogs
//! `<= 5 s` and zero sleeps toward the 15 s / 120 s client deadlines.
//!
//! Wires the REAL `wl_http::HttpGateway` into `wl_app::ChunkedEngine` and
//! `wl_app::DictationSession` across all 5 end-to-end loopback scenarios.

use std::collections::{BTreeMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value as JsonValue};
use wl_app::error::InjectionError;
use wl_app::injection::focus_guard::FocusGuard;
use wl_app::ports::KEYEVENTF_UNICODE;
use wl_app::usecases::quota_gate::QuotaGate;
use wl_app::{
    ActorClock, AudioBlockSink, AudioCapturePort, ChunkedEngine, ChunkedEngineConfig, ChunkedError,
    ClipboardPort, CopyError, DictationSession, ForegroundPort, InjectorPort, InputEvent,
    PresenceError, ProviderGatewayPort, RecorderError, SessionFactories, SessionTyperPort,
    SessionUiPort, SleeperPort, SpanRegistry, TyperActor, TyperActorDeps, VadScorerPort,
    WindowToken, MAX_GAP_SUBMISSIONS,
};
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::{
    base64_encode, pcm16_to_wav_bytes, quota_engine_id, EmissionOut, Map, SegmentIn, SegmentStatus,
    SessionState, VadConfig, Value, PCM_SAMPLE_RATE_HZ, WINDOW_BYTES,
};
use wl_http::{fetch_models, HttpGateway, ProviderError};

/// Fast wall-clock watchdog (`<= 5 s`): any call drifting toward client
/// timeouts fails fast instead of hanging CI.
const WATCHDOG: Duration = Duration::from_secs(5);

/// Server-side socket I/O bound so the double never stalls a worker thread.
const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Bounded drain after half-close so queued bytes are never discarded prematurely
/// on Windows under concurrent test/worker contention (returns immediately on peer FIN).
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Non-blocking accept poll cadence.
const ACCEPT_POLL: Duration = Duration::from_millis(2);

/// Brief backoff when retrying a transient `WouldBlock` read on Windows.
const TRANSIENT_READ_POLL: Duration = Duration::from_millis(1);

/// Bounded request head and body limits for the test double.
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Test-only synthetic bearer sentinel — never a live credential.
const SENTINEL_KEY: &str = "sk-qa-phase23-chunked-sentinel-7c2";

/// Serializes all loopback tests in this binary so ephemeral ports and source
/// ports never churn across concurrent cases.
static GATE: Mutex<()> = Mutex::new(());

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn call_within<T, F>(label: &str, budget: Duration, call: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = sender.send(call());
    });
    let value = match receiver.recv_timeout(budget) {
        Ok(value) => value,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("{label} exceeded watchdog {budget:?} instead of failing fast")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{label} panicked on worker thread instead of returning")
        }
    };
    let _ = worker.join();
    value
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    head: String,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn request_line(&self) -> &str {
        self.head.lines().next().unwrap_or_default()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case(name) {
                Some(v.trim())
            } else {
                None
            }
        })
    }
}

enum ServerAction {
    Respond {
        status: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    },
    DropWithoutResponse,
}

type HandlerFn = Arc<dyn Fn(Option<&RecordedRequest>, usize) -> ServerAction + Send + Sync>;

struct ServerTelemetry {
    started_at: Instant,
    hits: AtomicUsize,
    completed: AtomicUsize,
    active: AtomicUsize,
    panics: AtomicUsize,
    io_errors: AtomicUsize,
    requests: Mutex<Vec<RecordedRequest>>,
    events: Mutex<Vec<String>>,
}

impl ServerTelemetry {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            hits: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            panics: AtomicUsize::new(0),
            io_errors: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, msg: String) {
        let elapsed = self.started_at.elapsed();
        lock(&self.events).push(format!("[+{elapsed:?}] {msg}"));
    }

    fn note_io_error(&self, msg: String) {
        self.io_errors.fetch_add(1, Ordering::SeqCst);
        self.note(msg);
    }

    fn note_panic(&self, msg: String) {
        self.panics.fetch_add(1, Ordering::SeqCst);
        self.note(msg);
    }

    fn trace(&self) -> String {
        let req_lines: Vec<String> = lock(&self.requests)
            .iter()
            .map(|r| format!("{} (body={}B)", r.request_line(), r.body.len()))
            .collect();
        let events = lock(&self.events).clone();
        format!(
            "hits={} completed={} active={} panics={} io_errors={} requests={:?} events={:?}",
            self.hits.load(Ordering::SeqCst),
            self.completed.load(Ordering::SeqCst),
            self.active.load(Ordering::SeqCst),
            self.panics.load(Ordering::SeqCst),
            self.io_errors.load(Ordering::SeqCst),
            req_lines,
            events
        )
    }
}

struct ActiveConnGuard<'a>(&'a AtomicUsize);

impl<'a> ActiveConnGuard<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for ActiveConnGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct LoopbackServer {
    addr: SocketAddr,
    telemetry: Arc<ServerTelemetry>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LoopbackServer {
    fn start(drop_before_read: bool, handler: HandlerFn) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .expect("127.0.0.1:0 ephemeral loopback bind must succeed");
        listener
            .set_nonblocking(true)
            .expect("loopback listener must accept non-blocking mode");
        let addr = listener
            .local_addr()
            .expect("bound loopback listener must expose local_addr");

        let telemetry = Arc::new(ServerTelemetry::new());
        let stop = Arc::new(AtomicBool::new(false));
        let worker_tel = Arc::clone(&telemetry);
        let worker_stop = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            let mut conn_threads: Vec<thread::JoinHandle<()>> = Vec::new();
            while !worker_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let hit_num = worker_tel.hits.fetch_add(1, Ordering::SeqCst) + 1;
                        if drop_before_read {
                            worker_tel.note(format!("hit#{hit_num} drop-on-accept"));
                            drop(stream);
                            continue;
                        }
                        let tel = Arc::clone(&worker_tel);
                        let cb = Arc::clone(&handler);
                        conn_threads.push(thread::spawn(move || {
                            handle_connection(stream, hit_num, &tel, &cb);
                        }));
                    }
                    Err(ref err)
                        if matches!(
                            err.kind(),
                            ErrorKind::WouldBlock | ErrorKind::Interrupted
                        ) =>
                    {
                        thread::sleep(ACCEPT_POLL);
                    }
                    Err(ref err)
                        if matches!(
                            err.kind(),
                            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                        ) =>
                    {
                        worker_tel.note_io_error(format!("accept transient err: {err}"));
                    }
                    Err(err) => {
                        worker_tel.note_io_error(format!("accept fatal err: {err}"));
                        break;
                    }
                }
            }
            for handle in conn_threads {
                let _ = handle.join();
            }
        });

        Self {
            addr,
            telemetry,
            stop,
            worker: Some(worker),
        }
    }

    fn drop_immediately() -> Self {
        Self::start(true, Arc::new(|_, _| ServerAction::DropWithoutResponse))
    }

    fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest, usize) -> ServerAction + Send + Sync + 'static,
    {
        Self::start(
            false,
            Arc::new(move |req, hit_num| match req {
                Some(r) => handler(r, hit_num),
                None => ServerAction::DropWithoutResponse,
            }),
        )
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    fn hits(&self) -> usize {
        self.telemetry.hits.load(Ordering::SeqCst)
    }

    fn panics(&self) -> usize {
        self.telemetry.panics.load(Ordering::SeqCst)
    }

    fn io_errors(&self) -> usize {
        self.telemetry.io_errors.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        lock(&self.telemetry.requests).clone()
    }

    fn trace(&self) -> String {
        self.telemetry.trace()
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    hit_num: usize,
    tel: &Arc<ServerTelemetry>,
    handler: &HandlerFn,
) {
    let _active_guard = ActiveConnGuard::new(&tel.active);

    if let Err(err) = stream.set_nonblocking(false) {
        tel.note_io_error(format!("hit#{hit_num} set_nonblocking(false) failed: {err}"));
        return;
    }
    if let Err(err) = stream.set_nodelay(true) {
        tel.note_io_error(format!("hit#{hit_num} set_nodelay failed: {err}"));
    }
    if let Err(err) = stream.set_read_timeout(Some(SERVER_IO_TIMEOUT)) {
        tel.note_io_error(format!("hit#{hit_num} set_read_timeout failed: {err}"));
    }
    if let Err(err) = stream.set_write_timeout(Some(SERVER_IO_TIMEOUT)) {
        tel.note_io_error(format!("hit#{hit_num} set_write_timeout failed: {err}"));
    }

    let req = match read_request(&mut stream) {
        Ok(req) => req,
        Err(reason) => {
            tel.note_io_error(format!("hit#{hit_num} read_request failed: {reason}"));
            let _ = catch_unwind(AssertUnwindSafe(|| handler(None, hit_num)));
            return;
        }
    };

    let req_line = req.request_line().to_owned();
    let req_body_len = req.body.len();
    lock(&tel.requests).push(req.clone());

    let action = match catch_unwind(AssertUnwindSafe(|| handler(Some(&req), hit_num))) {
        Ok(action) => action,
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic".to_owned());
            tel.note_panic(format!("hit#{hit_num} handler panicked on {req_line}: {msg}"));
            drop(stream);
            return;
        }
    };

    match action {
        ServerAction::DropWithoutResponse => {
            tel.note(format!(
                "hit#{hit_num} {req_line} body={req_body_len}B -> drop-without-response"
            ));
            drop(stream);
        }
        ServerAction::Respond {
            status,
            content_type,
            body,
        } => {
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let mut wire = Vec::with_capacity(head.len() + body.len());
            wire.extend_from_slice(head.as_bytes());
            wire.extend_from_slice(&body);
            if let Err(err) = stream.write_all(&wire).and_then(|()| stream.flush()) {
                tel.note_io_error(format!(
                    "hit#{hit_num} {req_line} write/flush ({status}) failed: {err}"
                ));
                return;
            }
            tel.note(format!(
                "hit#{hit_num} {req_line} req_body={req_body_len}B -> {status} resp_body={}B",
                body.len()
            ));
            let _ = stream.shutdown(Shutdown::Write);
            let _ = stream.set_read_timeout(Some(DRAIN_TIMEOUT));
            let mut sink = [0_u8; 1024];
            loop {
                match stream.read(&mut sink) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(ref err) if err.kind() == ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            tel.completed.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn read_with_retries(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: Instant,
) -> std::io::Result<usize> {
    loop {
        match stream.read(buf) {
            Ok(n) => return Ok(n),
            Err(ref err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(ref err) if err.kind() == ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        ErrorKind::TimedOut,
                        "read timed out after WouldBlock retries",
                    ));
                }
                thread::sleep(TRANSIENT_READ_POLL);
            }
            Err(err) => return Err(err),
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Result<RecordedRequest, String> {
    let deadline = Instant::now() + SERVER_IO_TIMEOUT;
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 2048];
    let head_end = loop {
        if let Some(pos) = find_bytes(&buffer, b"\r\n\r\n") {
            break pos + 4;
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err(format!("request head exceeded {MAX_HEAD_BYTES} bytes"));
        }
        match read_with_retries(stream, &mut chunk, deadline) {
            Ok(0) => return Err(format!("eof before headers (read={}B)", buffer.len())),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(err) => return Err(format!("head read {:?}: {err}", err.kind())),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let body_len = content_length(&head).min(MAX_BODY_BYTES);
    let expected = head_end + body_len;
    while buffer.len() < expected {
        match read_with_retries(stream, &mut chunk, deadline) {
            Ok(0) => {
                return Err(format!(
                    "eof in body: received {} of {} bytes",
                    buffer.len().saturating_sub(head_end),
                    body_len
                ));
            }
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(err) => {
                return Err(format!(
                    "body read {:?} at {}/{}: {err}",
                    err.kind(),
                    buffer.len().saturating_sub(head_end),
                    body_len
                ));
            }
        }
    }
    buffer.truncate(expected);
    Ok(RecordedRequest {
        head,
        body: buffer[head_end..].to_vec(),
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
}

fn completion_json_bytes(content: &str) -> Vec<u8> {
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": content
            }
        }]
    })
    .to_string()
    .into_bytes()
}

// ============================================================================
// In-memory application test ports for DictationSession + TyperActor
// ============================================================================

#[derive(Default)]
struct FakeCapture {
    sink: Mutex<Option<AudioBlockSink>>,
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
}

impl AudioCapturePort for FakeCapture {
    fn start_block_stream(&self, on_block: AudioBlockSink) -> Result<(), RecorderError> {
        *lock(&self.sink) = Some(on_block);
        Ok(())
    }

    fn stop_block_stream(&self) -> Result<(), RecorderError> {
        *lock(&self.sink) = None;
        Ok(())
    }
}

#[derive(Default)]
struct FakeUi {
    statuses: Mutex<Vec<(String, String)>>,
}

impl FakeUi {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn statuses(&self) -> Vec<(String, String)> {
        lock(&self.statuses).clone()
    }
}

impl SessionUiPort for FakeUi {
    fn set_status(&self, message: &str, state: &str) {
        lock(&self.statuses).push((message.to_owned(), state.to_owned()));
    }

    fn show_indicator(&self, _title: &str, _detail: &str, _state: &str) {}
    fn hide_indicator(&self) {}
    fn beep(&self, _freq_hz: u32, _duration_ms: u32) {}
    fn is_exiting(&self) -> bool {
        false
    }
    fn set_processing(&self, _active: bool) {}
    fn on_processing_finished(&self) {}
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

struct RecordingTyper {
    inner: Arc<TyperActor<SharedFg>>,
    submitted: Mutex<Vec<EmissionOut>>,
}

impl RecordingTyper {
    fn new(inner: Arc<TyperActor<SharedFg>>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            submitted: Mutex::new(Vec::new()),
        })
    }

    fn submitted(&self) -> Vec<EmissionOut> {
        lock(&self.submitted).clone()
    }
}

impl SessionTyperPort for RecordingTyper {
    fn start(&self) {
        self.inner.start();
    }

    fn submit(&self, emission: EmissionOut) -> bool {
        lock(&self.submitted).push(emission.clone());
        self.inner.submit(emission)
    }

    fn abort(&self) {
        self.inner.abort();
    }

    fn stop(&self) {
        self.inner.stop();
    }

    fn typed_any(&self) -> bool {
        self.inner.typed_any()
    }

    fn reset_focus_target(&self) {
        self.inner.focus_guard().reset_target();
    }

    fn registry(&self) -> &Arc<SpanRegistry> {
        self.inner.registry()
    }

    fn focus_unchanged(&self) -> bool {
        self.inner.focus_guard().unchanged()
    }

    fn tap_back(&self, count: i32) -> Result<(), InjectionError> {
        self.inner.tap_back(count)
    }

    fn type_text(&self, text: &str) -> Result<(), InjectionError> {
        self.inner.type_text(text)
    }

    fn paste_clipboard(&self, text: &str) -> Result<(), InjectionError> {
        self.inner.paste_clipboard(text)
    }
}

struct TyperRig {
    typer: Arc<RecordingTyper>,
    injector: Arc<FakeInjector>,
}

fn build_typer_rig() -> TyperRig {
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
        registry,
        clock,
    )
    .with_insertion_mode("insert")
    .with_max_gap(MAX_GAP_SUBMISSIONS)
    .with_poll_interval(Duration::from_millis(5));
    let actor = Arc::new(TyperActor::new(deps));
    TyperRig {
        typer: RecordingTyper::new(actor),
        injector,
    }
}

fn custom_chunked_view(base_url: &str, cleanup_mode: &str) -> Map<String, Value> {
    let mut view = Map::new();
    view.insert(
        "dictation_mode".to_owned(),
        Value::String("chunked".to_owned()),
    );
    view.insert("provider".to_owned(), Value::String("custom".to_owned()));
    view.insert(
        "provider_base_url".to_owned(),
        Value::String(base_url.to_owned()),
    );
    // Empty `chunked_engine` must inherit from `provider = "custom"`.
    view.insert("chunked_engine".to_owned(), Value::String(String::new()));
    view.insert(
        "model".to_owned(),
        Value::String("wl-custom-model".to_owned()),
    );
    view.insert(
        "cleanup_mode".to_owned(),
        Value::String(cleanup_mode.to_owned()),
    );
    view
}

fn custom_keys() -> BTreeMap<String, String> {
    let mut keys = BTreeMap::new();
    keys.insert("custom".to_owned(), SENTINEL_KEY.to_owned());
    keys
}

fn session_forensics(session: &DictationSession, ui: &FakeUi, server: &LoopbackServer) -> String {
    format!(
        "state={:?} segments={:?} notices={:?} emissions={} ui_statuses={:?} server={}",
        session.state(),
        session.segments(),
        session.notices(),
        session.emissions().len(),
        ui.statuses(),
        server.trace()
    )
}

// ============================================================================
// 1. DictationSession chunked + custom + cloud cleanup -> HttpGateway E2E
// ============================================================================

#[test]
fn dictation_session_chunked_custom_cloud_emits_ordered_phrases_with_bearer_auth_and_quota() {
    let _gate = gate();

    let seg0_b64 = base64_encode(&pcm16_to_wav_bytes(
        &vec![0x01_u8; 4 * WINDOW_BYTES],
        PCM_SAMPLE_RATE_HZ,
    ));
    let seg1_b64 = base64_encode(&pcm16_to_wav_bytes(
        &vec![0x02_u8; 4 * WINDOW_BYTES],
        PCM_SAMPLE_RATE_HZ,
    ));

    let server = LoopbackServer::with_handler(move |req, _| {
        assert_eq!(req.request_line(), "POST /chat/completions HTTP/1.1");
        let parsed: JsonValue =
            serde_json::from_slice(&req.body).expect("request body must be valid JSON");
        let content = &parsed["messages"][0]["content"];
        if content.is_array() {
            let audio_b64 = content[1]["input_audio"]["data"]
                .as_str()
                .expect("stage-1 input_audio.data must be a string");
            if audio_b64 == seg0_b64 {
                return ServerAction::Respond {
                    status: "200 OK",
                    content_type: "application/json",
                    body: completion_json_bytes("raw-seg-zero"),
                };
            }
            if audio_b64 == seg1_b64 {
                return ServerAction::Respond {
                    status: "200 OK",
                    content_type: "application/json",
                    body: completion_json_bytes("raw-seg-one"),
                };
            }
            panic!("unexpected audio payload on stage-1 request");
        }
        let prompt = content
            .as_str()
            .expect("stage-2 message content must be a string");
        if prompt.contains("raw-seg-zero") {
            return ServerAction::Respond {
                status: "200 OK",
                content_type: "application/json",
                body: completion_json_bytes("clean first phrase"),
            };
        }
        if prompt.contains("raw-seg-one") {
            return ServerAction::Respond {
                status: "200 OK",
                content_type: "application/json",
                body: completion_json_bytes("clean second phrase"),
            };
        }
        panic!("unexpected stage-2 prompt content");
    });

    let capture = FakeCapture::new();
    let ui = FakeUi::new();
    let typer_rig = build_typer_rig();
    let typer_for_factory = Arc::clone(&typer_rig.typer);
    let scores = vec![
        0.9, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0, 0.9, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0,
    ];

    let mut factories = SessionFactories::with_ports(capture.clone(), Arc::new(HttpGateway));
    factories.ui = ui.clone();
    factories.clock = Arc::new(|| 10_000_i64);
    factories.drain_timeout = WATCHDOG;
    factories.join_timeout = Duration::from_secs(2);
    factories.vad_config = VadConfig {
        onset_windows: 2,
        pause_windows: 3,
        ..VadConfig::default()
    };
    factories.vad_scorer_factory = Some(Box::new(move |_| {
        Box::new(ScriptedVadScorer::new(scores.clone()))
    }));
    factories.typer_factory = Some(Box::new(move |_| {
        Arc::clone(&typer_for_factory) as Arc<dyn SessionTyperPort>
    }));

    let view = custom_chunked_view(&server.base_url(), "cloud");
    let keys = custom_keys();
    let mut session = DictationSession::new(factories);

    let started = Instant::now();
    assert!(session.maybe_start(&view, &keys));
    assert_eq!(session.state(), SessionState::Recording);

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
    assert!(
        session.wait_until_idle(WATCHDOG),
        "chunked session must reach Idle well inside watchdog; {}",
        session_forensics(&session, &ui, &server)
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < WATCHDOG,
        "end-to-end session took {elapsed:?}, past watchdog {WATCHDOG:?}; {}",
        session_forensics(&session, &ui, &server)
    );
    assert_eq!(
        session.state(),
        SessionState::Idle,
        "{}",
        session_forensics(&session, &ui, &server)
    );
    assert_eq!(
        server.panics(),
        0,
        "server handler panicked; {}",
        session_forensics(&session, &ui, &server)
    );
    assert_eq!(
        server.io_errors(),
        0,
        "server recorded socket I/O errors; {}",
        session_forensics(&session, &ui, &server)
    );
    assert!(
        session.notices().is_empty(),
        "happy path must emit no degraded notices; {}",
        session_forensics(&session, &ui, &server)
    );

    assert_eq!(
        server.hits(),
        4,
        "2 segments x 2 stages = 4 POST /chat/completions calls; {}",
        session_forensics(&session, &ui, &server)
    );
    let recorded = server.requests();
    assert_eq!(
        recorded.len(),
        4,
        "all 4 requests must be recorded; {}",
        session_forensics(&session, &ui, &server)
    );
    let expected_auth = format!("Bearer {SENTINEL_KEY}");
    for req in &recorded {
        assert_eq!(req.request_line(), "POST /chat/completions HTTP/1.1");
        assert!(
            !req.request_line().contains(SENTINEL_KEY),
            "bearer key must never ride the request line"
        );
        assert_eq!(
            req.header("Authorization"),
            Some(expected_auth.as_str()),
            "Authorization: Bearer <sentinel> must ride every request"
        );
    }

    let emissions = session.emissions();
    assert_eq!(
        emissions.len(),
        2,
        "expected 2 ordered emissions; {}",
        session_forensics(&session, &ui, &server)
    );
    assert_eq!(emissions[0].text, "clean first phrase");
    assert_eq!(emissions[0].segment_seq, 0);
    assert_eq!(emissions[0].emission_seq, 0);
    assert_eq!(emissions[1].text, "clean second phrase");
    assert_eq!(emissions[1].segment_seq, 1);
    assert_eq!(emissions[1].emission_seq, 1);

    let submitted = typer_rig.typer.submitted();
    assert_eq!(submitted.len(), 2);
    assert_eq!(submitted[0].text, "clean first phrase");
    assert_eq!(submitted[0].emission_seq, 0);
    assert_eq!(submitted[1].text, "clean second phrase");
    assert_eq!(submitted[1].emission_seq, 1);
    assert_eq!(
        typer_rig.injector.unicode_phrases(),
        vec!["clean first phrase", "clean second phrase"]
    );

    let expected_engine_id = quota_engine_id("", "custom");
    assert_eq!(expected_engine_id, "chat:custom");
    let quota = session.quota_snapshot();
    let row = quota
        .iter()
        .find(|(id, _)| id == &expected_engine_id)
        .expect("chat:custom quota row must exist");
    assert!(
        row.1
            .iter()
            .any(|(win, used, _, _)| win == "day" && *used == 2),
        "day window must record 2 units (1 per segment): {:?}",
        row.1
    );
    assert!(
        row.1
            .iter()
            .any(|(win, used, _, _)| win == "minute" && *used == 2),
        "minute window must record 2 dispatches (1 per segment): {:?}",
        row.1
    );

    let segments = session.segments();
    assert_eq!(segments.len(), 2);
    assert!(segments
        .iter()
        .all(|seg| seg.status == SegmentStatus::Confirmed));
}

// ============================================================================
// 2. Zero auto-retry on billable POST /chat/completions (drop(stream))
// ============================================================================

#[test]
fn chunked_engine_zero_auto_retry_on_billable_chat_completion_drop() {
    let _gate = gate();
    let server = LoopbackServer::drop_immediately();
    let base_url = server.base_url();

    let started = Instant::now();
    let outcome = call_within("ChunkedEngine::process(drop)", WATCHDOG, move || {
        let gateway = HttpGateway;
        let quota = Arc::new(Mutex::new(QuotaGate::for_session(
            "chat:custom".to_owned(),
            &Map::new(),
            Arc::new(|| 1_000_i64),
        )));
        let mut engine = ChunkedEngine::new(&gateway, quota);
        let config = ChunkedEngineConfig {
            chunked_engine: "custom".to_owned(),
            chunked_asr_model: String::new(),
            provider_id: "custom".to_owned(),
            provider_base_url: base_url,
            dialect: "openai".to_owned(),
            transcription_model: "wl-custom-model".to_owned(),
            post_model: "wl-custom-model".to_owned(),
            cleanup_mode: "cloud".to_owned(),
            cleanup_model: String::new(),
            target_language: String::new(),
            gemini_enabled: false,
            api_keys: custom_keys(),
        };
        engine.start(config).expect("start succeeds offline");
        let seg = SegmentIn {
            segment_seq: 0,
            pcm16: vec![0x01_u8; WINDOW_BYTES],
            speech_start_s: 0.0,
            speech_end_s: 0.1,
            audio_seconds: 0.1,
        };
        engine.process(&seg)
    });
    let elapsed = started.elapsed();

    assert!(
        matches!(
            outcome,
            Err(ChunkedError::Transport(AttemptFailure::Transport(_)))
        ),
        "dropped connection must surface as ChunkedError::Transport(Transport(_)), got {outcome:?}"
    );
    assert_eq!(
        server.hits(),
        1,
        "billable POST /chat/completions must NEVER auto-retry (zero double-bill)"
    );
    assert!(
        elapsed < WATCHDOG,
        "dropped connection verdict took {elapsed:?}, past watchdog {WATCHDOG:?}"
    );
    let rendered = format!("{outcome:?}");
    assert!(
        !rendered.contains(SENTINEL_KEY),
        "sentinel key must never leak into error Debug: {rendered}"
    );
}

// ============================================================================
// 3. Stage-2 failure no-raw-fallback through DictationSession + HttpGateway
// ============================================================================

#[test]
fn dictation_session_stage2_failure_never_leaks_raw_transcript_or_retries() {
    let _gate = gate();
    let stage1_hits = Arc::new(AtomicUsize::new(0));
    let stage2_hits = Arc::new(AtomicUsize::new(0));
    let s1_count = Arc::clone(&stage1_hits);
    let s2_count = Arc::clone(&stage2_hits);

    let server = LoopbackServer::with_handler(move |req, _| {
        assert_eq!(req.request_line(), "POST /chat/completions HTTP/1.1");
        let parsed: JsonValue =
            serde_json::from_slice(&req.body).expect("request body must be valid JSON");
        if parsed["messages"][0]["content"].is_array() {
            s1_count.fetch_add(1, Ordering::SeqCst);
            return ServerAction::Respond {
                status: "200 OK",
                content_type: "application/json",
                body: completion_json_bytes("RAW_STAGE1_MUST_NOT_LEAK"),
            };
        }
        s2_count.fetch_add(1, Ordering::SeqCst);
        ServerAction::Respond {
            status: "500 Internal Server Error",
            content_type: "application/json",
            body: json!({"error": {"message": "stage2 failed", "type": "server_error"}})
                .to_string()
                .into_bytes(),
        }
    });

    let capture = FakeCapture::new();
    let ui = FakeUi::new();
    let typer_rig = build_typer_rig();
    let typer_for_factory = Arc::clone(&typer_rig.typer);
    let scores = vec![0.9, 0.9, 0.9, 0.9, 0.0, 0.0, 0.0];

    let mut factories = SessionFactories::with_ports(capture.clone(), Arc::new(HttpGateway));
    factories.ui = ui.clone();
    factories.clock = Arc::new(|| 20_000_i64);
    factories.drain_timeout = WATCHDOG;
    factories.join_timeout = Duration::from_secs(2);
    factories.vad_config = VadConfig {
        onset_windows: 2,
        pause_windows: 3,
        ..VadConfig::default()
    };
    factories.vad_scorer_factory = Some(Box::new(move |_| {
        Box::new(ScriptedVadScorer::new(scores.clone()))
    }));
    factories.typer_factory = Some(Box::new(move |_| {
        Arc::clone(&typer_for_factory) as Arc<dyn SessionTyperPort>
    }));

    let view = custom_chunked_view(&server.base_url(), "cloud");
    let keys = custom_keys();
    let mut session = DictationSession::new(factories);

    let started = Instant::now();
    assert!(session.maybe_start(&view, &keys));
    for _ in 0..4 {
        capture.push_block(vec![0x01_u8; WINDOW_BYTES]);
    }
    for _ in 0..3 {
        capture.push_block(vec![0x00_u8; WINDOW_BYTES]);
    }
    session.request_stop();
    assert!(
        session.wait_until_idle(WATCHDOG),
        "session must return Idle inside watchdog"
    );
    assert!(started.elapsed() < WATCHDOG);

    assert!(
        session.emissions().is_empty(),
        "stage-2 failure must emit zero finalized phrases"
    );
    assert!(
        typer_rig.typer.submitted().is_empty(),
        "typer must receive 0 submitted emissions"
    );
    assert!(
        typer_rig.injector.unicode_phrases().is_empty(),
        "injector must receive 0 typed phrases"
    );
    assert!(
        typer_rig.injector.chunks().is_empty(),
        "injector must receive 0 event chunks"
    );

    assert_eq!(stage1_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        stage2_hits.load(Ordering::SeqCst),
        1,
        "stage-2 HTTP 500 must receive EXACTLY 1 request (zero retry)"
    );
    assert_eq!(server.hits(), 2);

    let notices = session.notices();
    assert!(
        notices.iter().any(|n| n.kind == "unit_error"),
        "expected unit_error notice, got {notices:?}"
    );
    for notice in &notices {
        assert!(
            !notice.detail.contains("RAW_STAGE1_MUST_NOT_LEAK")
                && !notice.kind.contains("RAW_STAGE1_MUST_NOT_LEAK")
                && !notice.engine_id.contains("RAW_STAGE1_MUST_NOT_LEAK")
                && !notice.reset_hint.contains("RAW_STAGE1_MUST_NOT_LEAK")
                && !format!("{notice:?}").contains("RAW_STAGE1_MUST_NOT_LEAK"),
            "raw stage-1 text leaked into notice: {notice:?}"
        );
        assert!(
            !notice.detail.contains(SENTINEL_KEY),
            "sentinel key leaked into notice: {notice:?}"
        );
    }

    for (msg, state) in &ui.statuses() {
        assert!(
            !msg.contains("RAW_STAGE1_MUST_NOT_LEAK")
                && !state.contains("RAW_STAGE1_MUST_NOT_LEAK"),
            "raw stage-1 text leaked into UI status: ({msg:?}, {state:?})"
        );
        assert!(
            !msg.contains(SENTINEL_KEY),
            "sentinel key leaked into UI status: ({msg:?}, {state:?})"
        );
    }

    let segments = session.segments();
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].status, SegmentStatus::Failed);
}

// ============================================================================
// 4. HttpGateway::probe_presence & fetch_models single bounded retry
// ============================================================================

#[test]
fn http_gateway_probe_presence_and_fetch_models_bounded_retry_and_definitive_statuses() {
    let _gate = gate();

    // 4a) probe_presence returns Ok(()) on loopback HTTP 404.
    {
        let server = LoopbackServer::with_handler(|req, _| {
            assert!(req.request_line().starts_with("GET /"));
            ServerAction::Respond {
                status: "404 Not Found",
                content_type: "text/plain",
                body: b"not found".to_vec(),
            }
        });
        let base = server.base_url();
        let started = Instant::now();
        let outcome = call_within("HttpGateway::probe_presence(404)", WATCHDOG, move || {
            HttpGateway.probe_presence(&base, Duration::from_secs(2))
        });
        assert_eq!(outcome, Ok(()));
        assert_eq!(server.hits(), 1);
        assert!(started.elapsed() < WATCHDOG);
    }

    // 4b) probe_presence returns Err(PresenceError) on refused loopback port.
    {
        let probe = TcpListener::bind(("127.0.0.1", 0)).expect("ephemeral loopback bind");
        let port = probe.local_addr().expect("local_addr").port();
        drop(probe);
        let base = format!("http://127.0.0.1:{port}");
        let started = Instant::now();
        let outcome = call_within(
            "HttpGateway::probe_presence(refused)",
            WATCHDOG,
            move || HttpGateway.probe_presence(&base, Duration::from_secs(2)),
        );
        assert_eq!(outcome, Err(PresenceError));
        assert!(started.elapsed() < WATCHDOG);
    }

    // 4c) fetch_models retries a dropped connection EXACTLY ONCE (2 connections -> Ok(sorted unique)).
    {
        let server = LoopbackServer::start(
            false,
            Arc::new(|req, hit_num| {
                if hit_num == 1 {
                    return ServerAction::DropWithoutResponse;
                }
                let recorded = req.expect("second attempt must deliver HTTP request");
                assert_eq!(recorded.request_line(), "GET /models HTTP/1.1");
                assert_eq!(
                    recorded.header("Authorization"),
                    Some(format!("Bearer {SENTINEL_KEY}").as_str())
                );
                ServerAction::Respond {
                    status: "200 OK",
                    content_type: "application/json",
                    body: json!({
                        "data": [
                            {"id": "zeta"},
                            {"id": "alpha"},
                            {"id": "zeta"},
                            {"id": "  beta  "},
                            {"id": ""}
                        ]
                    })
                    .to_string()
                    .into_bytes(),
                }
            }),
        );
        let base = server.base_url();
        let started = Instant::now();
        let outcome = call_within("fetch_models(drop then 200)", WATCHDOG, move || {
            fetch_models(&base, Some(SENTINEL_KEY))
        });
        assert_eq!(
            outcome,
            Ok(vec![
                "alpha".to_owned(),
                "beta".to_owned(),
                "zeta".to_owned()
            ])
        );
        assert_eq!(
            server.hits(),
            2,
            "fetch_models must retry dropped connection EXACTLY ONCE"
        );
        assert!(started.elapsed() < WATCHDOG);
    }

    // 4d) fetch_models NEVER retries completed HTTP 401 and HTTP 500.
    for (status_line, code) in [
        ("401 Unauthorized", 401_u16),
        ("500 Internal Server Error", 500_u16),
    ] {
        let server = LoopbackServer::with_handler(move |req, _| {
            assert_eq!(req.request_line(), "GET /models HTTP/1.1");
            ServerAction::Respond {
                status: status_line,
                content_type: "application/json",
                body: json!({"error": {"code": code}}).to_string().into_bytes(),
            }
        });
        let base = server.base_url();
        let started = Instant::now();
        let outcome = call_within("fetch_models(definitive)", WATCHDOG, move || {
            fetch_models(&base, Some(SENTINEL_KEY))
        });
        assert_eq!(
            outcome,
            Err(AttemptFailure::Definitive(ProviderError::HttpStatus(code))),
            "completed HTTP {code} must return AttemptFailure::Definitive"
        );
        assert_eq!(
            server.hits(),
            1,
            "completed HTTP {code} must NEVER be retried"
        );
        assert!(started.elapsed() < WATCHDOG);
    }
}

// ============================================================================
// 5. Groq multipart HTTPS-only H4/D9 & ChunkedEngine size bounds pre-socket
// ============================================================================

#[test]
fn groq_multipart_https_only_and_chunked_engine_size_bounds_fail_before_socket() {
    let _gate = gate();
    let server = LoopbackServer::with_handler(|_, _| ServerAction::Respond {
        status: "200 OK",
        content_type: "application/json",
        body: completion_json_bytes("never reached"),
    });
    let base_url = server.base_url();

    // 5a) HttpGateway::transcribe_multipart rejects plain http://127.0.0.1:<port> before socket.
    let base_for_multipart = base_url.clone();
    let started = Instant::now();
    let multipart_outcome = call_within(
        "HttpGateway::transcribe_multipart(http loopback)",
        WATCHDOG,
        move || {
            HttpGateway.transcribe_multipart(
                &base_for_multipart,
                Some(SENTINEL_KEY),
                &[("model", "whisper-large-v3-turbo")],
                ("file", "segment.wav", "audio/wav", b"RIFF"),
            )
        },
    );
    assert_eq!(
        multipart_outcome,
        Err(AttemptFailure::Definitive(ProviderReject::InvalidBaseUrl))
    );
    assert_eq!(
        server.hits(),
        0,
        "InvalidBaseUrl must fail closed BEFORE opening any socket"
    );
    assert!(started.elapsed() < WATCHDOG);

    // 5b) ChunkedEngine::process rejects > 25 MiB audio fail-closed before calling HttpGateway.
    let oversized_pcm = vec![0_u8; 25 * 1024 * 1024 + 2];
    let started_size = Instant::now();
    let size_outcome = call_within("ChunkedEngine::process(oversized)", WATCHDOG, move || {
        let gateway = HttpGateway;
        let quota = Arc::new(Mutex::new(QuotaGate::for_session(
            "chat:custom".to_owned(),
            &Map::new(),
            Arc::new(|| 1_000_i64),
        )));
        let mut engine = ChunkedEngine::new(&gateway, quota);
        let config = ChunkedEngineConfig {
            chunked_engine: "custom".to_owned(),
            chunked_asr_model: String::new(),
            provider_id: "custom".to_owned(),
            provider_base_url: base_url,
            dialect: "openai".to_owned(),
            transcription_model: "wl-custom-model".to_owned(),
            post_model: "wl-custom-model".to_owned(),
            cleanup_mode: "off".to_owned(),
            cleanup_model: String::new(),
            target_language: String::new(),
            gemini_enabled: false,
            api_keys: custom_keys(),
        };
        engine.start(config).expect("start succeeds offline");
        let seg = SegmentIn {
            segment_seq: 0,
            pcm16: oversized_pcm,
            speech_start_s: 0.0,
            speech_end_s: 800.0,
            audio_seconds: 800.0,
        };
        engine.process(&seg)
    });
    assert_eq!(
        size_outcome,
        Err(ChunkedError::AudioTooLarge { label: "20 MB" })
    );
    assert_eq!(
        server.hits(),
        0,
        "oversized > 25 MiB audio must fail closed BEFORE calling HttpGateway"
    );
    assert!(started_size.elapsed() < WATCHDOG);
}
