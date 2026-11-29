//! A6 §8.2 / §8.3 / §8.4 plus the driver halves of §8.1 / §8.5 and the Q2
//! divergence guard — headless `LiveCloudEngine` suite (proposal a6-live §8;
//! Tier 3, QA-owned).
//!
//! NO WebSocket and NO live provider call: every transport verdict comes
//! from the scripted [`FakeTransport`] below, whose only "socket" is the
//! in-memory [`FakeConn`] (no DNS, no TLS, no key leaves the process). The
//! four headline proofs demanded of this slice:
//! * **C4 absent transport fails closed** — no adapter ⇒ `TransportUnavailable`
//!   before any connection, machine stays `Armed`, `push_audio`/`flush` are
//!   guarded no-ops.
//! * **C2 consent precedes cloud start** — `ConsentRequired` fires with ZERO
//!   transport calls; order counters pin consent → key → transport.
//! * **R5 reconnect exhaustion** — exactly `MAX_RECONNECTS` scheduled
//!   reconnects, then exactly ONE `unit_error` notice (sink-twice guard).
//! * **Q2 live never reserves** — zero quota mutation while a session runs;
//!   the only mutation is the idempotent settle (`charge(0)` + vendor
//!   elapsed), and the live sources never name `reserve_shared`.
//!
//! Scope fence: behaviour vectors ONLY — no parity row of
//! `docs/parity/RUST_PARITY_CHECKLIST.md` is opened or marked and no
//! production Rust file is edited.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use wl_app::ports::live_stream::{DegradedSink, EmitFn, LiveSeams};
use wl_app::ports::live_transport::{AuthHeader, LiveConnection, LiveEndpoint, LiveTransportPort};
use wl_app::ports::{LiveEngineConfig, LiveStreamEngine};
use wl_app::usecases::live_cloud_engine::LiveCloudEngine;
use wl_app::usecases::live_error::{
    LiveStartError, DEGRADED_MESSAGE, LIVE_SOON_MESSAGE, WS_TRANSPORT_MESSAGE,
};
use wl_app::usecases::quota_gate::{settle_cloud_live_shared, Clock, QuotaGate, SharedQuotaGate};
use wl_domain::dictation::EmissionOut;
use wl_domain::gemini_gate::CONSENT_MESSAGE;
use wl_domain::live::{
    LiveCommand, LiveEngineKind, LiveServerEvent, NoticeKind, Phase, TransportFailure,
};
use wl_domain::Map;

/// TEST SENTINEL — never a live credential; proves key material can never be
/// observed in rendered copy or in transport counters (D11 / D9).
const SENTINEL_KEY: &str = "sk-qa-sentinel-live-9f3c1a7e";

/// Poll budget for reader-thread driven states (Degraded / emissions).
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

// ------------------------------ test doubles -----------------------------

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// In-memory "socket": scripted events out, recorded frames in. `close` is
/// idempotent and MUST unblock a pending `recv` (the R7 join contract).
#[derive(Clone)]
struct FakeConn {
    state: Arc<Mutex<FakeConnState>>,
    woken: Arc<Condvar>,
}

#[derive(Default)]
struct FakeConnState {
    events: VecDeque<Result<LiveServerEvent, TransportFailure>>,
    sends: Vec<LiveCommand>,
    closed: bool,
}

impl FakeConn {
    fn new(events: Vec<Result<LiveServerEvent, TransportFailure>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeConnState {
                events: events.into(),
                ..FakeConnState::default()
            })),
            woken: Arc::new(Condvar::new()),
        }
    }

    fn sends(&self) -> Vec<LiveCommand> {
        lock(&self.state).sends.clone()
    }

    fn closed(&self) -> bool {
        lock(&self.state).closed
    }
}

impl LiveConnection for FakeConn {
    fn send(&self, command: LiveCommand) -> Result<(), TransportFailure> {
        let mut state = lock(&self.state);
        if state.closed {
            return Err(TransportFailure::Closed);
        }
        state.sends.push(command);
        Ok(())
    }

    fn recv(&self) -> Result<LiveServerEvent, TransportFailure> {
        let mut state = lock(&self.state);
        loop {
            if let Some(event) = state.events.pop_front() {
                return event;
            }
            if state.closed {
                return Err(TransportFailure::Closed);
            }
            state = match self.woken.wait_timeout(state, Duration::from_millis(10)) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.woken.notify_all();
    }
}

/// Scripted transport double — the ONLY seam a verdict can come from.
/// Every `probe`/`open` is counted, which is how "the consent gate fired
/// before ANY transport call" is proven from the outside.
#[derive(Default)]
struct FakeTransport {
    probes: AtomicUsize,
    opens: AtomicUsize,
    probe_verdicts: Mutex<VecDeque<Result<(), TransportFailure>>>,
    open_verdicts: Mutex<VecDeque<Result<(), TransportFailure>>>,
    conn_scripts: Mutex<VecDeque<Vec<Result<LiveServerEvent, TransportFailure>>>>,
    conns: Mutex<Vec<FakeConn>>,
}

impl FakeTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Empty queue ⇒ every probe answers `Ok` (a present, working adapter).
    fn script_probes(&self, verdicts: Vec<Result<(), TransportFailure>>) {
        *lock(&self.probe_verdicts) = verdicts.into();
    }

    /// Empty queue ⇒ every open answers `Ok` and builds an in-memory conn.
    fn script_opens(&self, verdicts: Vec<Result<(), TransportFailure>>) {
        *lock(&self.open_verdicts) = verdicts.into();
    }

    fn script_conns(&self, scripts: Vec<Vec<Result<LiveServerEvent, TransportFailure>>>) {
        *lock(&self.conn_scripts) = scripts.into();
    }

    fn probe_count(&self) -> usize {
        self.probes.load(Ordering::SeqCst)
    }

    fn open_count(&self) -> usize {
        self.opens.load(Ordering::SeqCst)
    }

    /// §8.2 "transport fake records ZERO calls".
    fn total_calls(&self) -> usize {
        self.probe_count() + self.open_count()
    }

    fn conn_count(&self) -> usize {
        lock(&self.conns).len()
    }

    fn first_conn(&self) -> FakeConn {
        lock(&self.conns)
            .first()
            .expect("the engine must have opened a connection")
            .clone()
    }
}

impl LiveTransportPort for FakeTransport {
    fn probe(&self) -> Result<(), TransportFailure> {
        self.probes.fetch_add(1, Ordering::SeqCst);
        lock(&self.probe_verdicts).pop_front().unwrap_or(Ok(()))
    }

    fn open(
        &self,
        _endpoint: LiveEndpoint,
        _auth: AuthHeader,
        _timeout_ms: u64,
    ) -> Result<Box<dyn LiveConnection>, TransportFailure> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        lock(&self.open_verdicts).pop_front().unwrap_or(Ok(()))?;
        let script = lock(&self.conn_scripts).pop_front().unwrap_or_default();
        let connection = FakeConn::new(script);
        lock(&self.conns).push(connection.clone());
        Ok(Box::new(connection))
    }
}

// ------------------------------ harness bits -----------------------------

/// Injected seams + epoch clock shared by the engine, the quota gate, and
/// the assertions: no `std::time` reading decides any verdict here.
struct Harness {
    epoch: Arc<AtomicI64>,
    sleeps: Arc<Mutex<Vec<u64>>>,
}

impl Harness {
    fn new() -> Self {
        Self {
            epoch: Arc::new(AtomicI64::new(1_000)),
            sleeps: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn seams(&self) -> LiveSeams {
        let started = Instant::now();
        let epoch = Arc::clone(&self.epoch);
        let sleeps = Arc::clone(&self.sleeps);
        LiveSeams {
            clock: Arc::new(move || started.elapsed().as_millis() as u64),
            // Recorded, NOT slept: the backoff sequence is asserted verbatim
            // (attempt 1 = 500 ms at jitter 1.0) without wall-clock delay.
            sleep: Arc::new(move |ms| lock(&sleeps).push(ms)),
            jitter: Arc::new(|| 1.0_f64),
            epoch: Arc::new(move || epoch.load(Ordering::SeqCst)),
        }
    }

    fn gate(&self, engine_id: &str) -> SharedQuotaGate {
        let clock: Clock = {
            let epoch = Arc::clone(&self.epoch);
            Arc::new(move || epoch.load(Ordering::SeqCst))
        };
        Arc::new(Mutex::new(QuotaGate::for_session(
            engine_id.to_owned(),
            &Map::new(),
            clock,
        )))
    }

    fn set_epoch(&self, value: i64) {
        self.epoch.store(value, Ordering::SeqCst);
    }

    fn sleeps(&self) -> Vec<u64> {
        lock(&self.sleeps).clone()
    }
}

fn silent_emit() -> EmitFn {
    Arc::new(|_emission: EmissionOut| {})
}

fn emission_log() -> (Arc<Mutex<Vec<EmissionOut>>>, EmitFn) {
    let log: Arc<Mutex<Vec<EmissionOut>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    let emit: EmitFn = Arc::new(move |emission| lock(&sink).push(emission));
    (log, emit)
}

fn emission_texts(log: &Arc<Mutex<Vec<EmissionOut>>>) -> Vec<String> {
    lock(log)
        .iter()
        .map(|emission| emission.text.clone())
        .collect()
}

fn all_final(log: &Arc<Mutex<Vec<EmissionOut>>>) -> bool {
    lock(log).iter().all(|emission| emission.is_final)
}

type NoticeRecord = (NoticeKind, String, String);

fn degraded_log() -> (Arc<Mutex<Vec<NoticeRecord>>>, DegradedSink) {
    let log: Arc<Mutex<Vec<NoticeRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    let degraded: DegradedSink = Arc::new(move |kind, message, engine_id| {
        lock(&sink).push((kind, message.to_owned(), engine_id.to_owned()));
    });
    (log, degraded)
}

fn config_for(key_slot: &str, gemini_enabled: bool, key: Option<&str>) -> LiveEngineConfig {
    let mut api_keys = BTreeMap::new();
    if let Some(value) = key {
        api_keys.insert(key_slot.to_owned(), value.to_owned());
    }
    LiveEngineConfig {
        model_size: "auto".to_owned(),
        gemini_enabled,
        api_keys,
    }
}

fn gemini_config(gemini_enabled: bool, key: Option<&str>) -> LiveEngineConfig {
    config_for("google-gemini", gemini_enabled, key)
}

fn openai_config(key: Option<&str>) -> LiveEngineConfig {
    config_for("openai", false, key)
}

fn window_used(gate: &SharedQuotaGate, window_id: &str) -> Option<i64> {
    let guard = lock(gate);
    let ledger = guard.snapshot();
    ledger.engines.values().next().and_then(|engine| {
        engine
            .windows
            .iter()
            .find(|window| window.window_id == window_id)
            .map(|window| window.used)
    })
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(2));
    }
    condition()
}

/// Build a cloud engine over a (possibly absent) transport with fresh seams.
fn engine_for(
    engine_id: &str,
    transport: Option<Arc<FakeTransport>>,
    gate: &SharedQuotaGate,
    harness: &Harness,
) -> LiveCloudEngine {
    match transport {
        Some(value) => {
            let port: Arc<dyn LiveTransportPort> = value;
            LiveCloudEngine::new(engine_id, Some(port), Arc::clone(gate), harness.seams())
        }
        None => LiveCloudEngine::new(engine_id, None, Arc::clone(gate), harness.seams()),
    }
}

// --------------------- §8.3 transport absent ⇒ fail closed ---------------

#[test]
fn absent_transport_fails_closed_before_any_connection_and_stays_armed() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");
    let mut engine = engine_for("gemini-live", None, &gate, &harness);

    let verdict = engine
        .start(gemini_config(true, Some(SENTINEL_KEY)), silent_emit())
        .expect_err("no adapter must fail closed");
    assert_eq!(
        verdict,
        LiveStartError::TransportUnavailable {
            reason: "no realtime transport adapter in this build"
        }
    );
    assert_eq!(verdict.to_string(), WS_TRANSPORT_MESSAGE);
    assert_eq!(engine.phase(), Phase::Armed, "the machine must never arm");

    // §8.3: NotStarted guards — total, bounded, and side-effect free.
    engine.push_audio(&[0_u8; 640]);
    engine.flush();
    engine.close();
    engine.close(); // idempotent teardown with nothing running

    assert_eq!(
        window_used(&gate, "minute"),
        Some(0),
        "no settle without start"
    );
    assert_eq!(window_used(&gate, "day"), Some(0));
}

#[test]
fn a_failing_transport_probe_fails_closed_before_any_open() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");
    let transport = FakeTransport::new();
    transport.script_probes(vec![Err(TransportFailure::Unavailable)]);
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);

    let verdict = engine
        .start(gemini_config(true, Some(SENTINEL_KEY)), silent_emit())
        .expect_err("probe failure must fail closed");
    assert_eq!(
        verdict,
        LiveStartError::TransportUnavailable {
            reason: "transport probe failed"
        }
    );
    assert_eq!(transport.probe_count(), 1, "the probe runs exactly once");
    assert_eq!(transport.open_count(), 0, "NO connection is ever attempted");
    assert_eq!(engine.phase(), Phase::Armed);
    engine.close();
    assert_eq!(window_used(&gate, "minute"), Some(0));
}

// --------------------- §8.2 consent / key / transport order --------------

#[test]
fn consent_refusal_precedes_key_and_transport_and_never_touches_the_transport() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");

    // Consent OFF, key PRESENT, transport PRESENT → consent wins.
    let transport = FakeTransport::new();
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);
    let verdict = engine
        .start(gemini_config(false, Some(SENTINEL_KEY)), silent_emit())
        .expect_err("consent must refuse first");
    assert_eq!(verdict, LiveStartError::ConsentRequired);
    assert_eq!(
        transport.total_calls(),
        0,
        "the transport fake must record ZERO calls on a consent refusal"
    );
    assert_eq!(engine.phase(), Phase::Armed, "consent refusal never arms");
    engine.close();

    // Consent OFF, key ABSENT, transport ABSENT → still consent: the first
    // gate is never skipped when a later gate would also have refused.
    let mut engine = engine_for("gemini-live", None, &gate, &harness);
    assert_eq!(
        engine
            .start(gemini_config(false, None), silent_emit())
            .expect_err("consent still refuses"),
        LiveStartError::ConsentRequired
    );
    engine.close();

    // Nothing ran: a refused start settles no quota.
    assert_eq!(window_used(&gate, "minute"), Some(0));
    assert_eq!(window_used(&gate, "day"), Some(0));
}

#[test]
fn key_refusal_precedes_the_probe_and_a_failing_probe_precedes_every_open() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");

    // Consent ON + key ABSENT → MissingKey, probe untouched (key before transport).
    let transport = FakeTransport::new();
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);
    assert_eq!(
        engine
            .start(gemini_config(true, None), silent_emit())
            .expect_err("a missing vendor key must fail closed"),
        LiveStartError::MissingKey {
            engine: LiveEngineKind::GeminiLive
        }
    );
    assert_eq!(
        transport.total_calls(),
        0,
        "key is checked BEFORE the transport"
    );
    assert_eq!(engine.phase(), Phase::Armed);
    engine.close();

    // Consent ON + key present + probe failure → transport verdict, NO open.
    let transport = FakeTransport::new();
    transport.script_probes(vec![Err(TransportFailure::Unavailable)]);
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);
    assert_eq!(
        engine
            .start(gemini_config(true, Some(SENTINEL_KEY)), silent_emit())
            .expect_err("probe failure fails closed"),
        LiveStartError::TransportUnavailable {
            reason: "transport probe failed"
        }
    );
    assert_eq!(transport.probe_count(), 1);
    assert_eq!(transport.open_count(), 0, "the probe gates every open");
    engine.close();
    assert_eq!(window_used(&gate, "minute"), Some(0), "nothing settled");
}

#[test]
fn openai_skips_the_gemini_consent_gate_but_key_and_unknown_ids_still_fail_first() {
    let harness = Harness::new();
    let gate = harness.gate("openai-realtime");

    // C7: `openai-realtime` is not Gemini-bound → consent OFF still arms,
    // and exactly ONE dial + ONE probe happen (all through the fake).
    let transport = FakeTransport::new();
    let mut engine = engine_for("openai-realtime", Some(transport.clone()), &gate, &harness);
    engine
        .start(openai_config(Some(SENTINEL_KEY)), silent_emit())
        .expect("openai-realtime must not consult the Gemini consent gate");
    assert_eq!(transport.probe_count(), 1);
    assert_eq!(transport.open_count(), 1);
    assert_eq!(engine.phase(), Phase::Connecting);
    engine.close();
    assert_eq!(engine.phase(), Phase::Closed);

    // …but the least-privilege key is still enforced, with zero transport calls.
    let transport = FakeTransport::new();
    let mut engine = engine_for("openai-realtime", Some(transport.clone()), &gate, &harness);
    assert_eq!(
        engine
            .start(openai_config(None), silent_emit())
            .expect_err("missing openai key fails closed"),
        LiveStartError::MissingKey {
            engine: LiveEngineKind::OpenAiRealtime
        }
    );
    assert_eq!(transport.total_calls(), 0);
    engine.close();

    // C1: an unknown engine id fails BEFORE consent, key, and transport.
    let mut engine = engine_for("realtime-preview", None, &gate, &harness);
    assert_eq!(
        engine
            .start(gemini_config(false, None), silent_emit())
            .expect_err("unknown ids never coerce into a kind"),
        LiveStartError::EngineUnavailable {
            message: LIVE_SOON_MESSAGE,
            reason: "phase not shipped"
        }
    );
    assert_eq!(engine.phase(), Phase::Armed);
    engine.close();
}

#[test]
fn the_consent_verdict_renders_no_url_host_header_or_key() {
    let verdict = LiveStartError::ConsentRequired;
    let rendered = format!("{verdict} {verdict:?}");
    assert_eq!(verdict.to_string(), CONSENT_MESSAGE, "single copy, D11");
    for needle in [
        "http",
        "wss",
        "://",
        "googleapis",
        "generativelanguage",
        "google-gemini",
        "api-key",
        "Bearer",
        SENTINEL_KEY,
        "sk-",
    ] {
        assert!(
            !rendered.contains(needle),
            "leaked `{needle}` in: {rendered}"
        );
    }
}

#[test]
fn an_initial_connect_failure_is_typed_network_and_never_arms() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");
    let transport = FakeTransport::new();
    transport.script_opens(vec![Err(TransportFailure::Connect)]);
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);

    let verdict = engine
        .start(gemini_config(true, Some(SENTINEL_KEY)), silent_emit())
        .expect_err("the first dial must fail closed");
    assert_eq!(
        verdict,
        LiveStartError::Network {
            engine: LiveEngineKind::GeminiLive,
            failure: TransportFailure::Connect
        }
    );
    let rendered = verdict.to_string();
    assert!(
        rendered.starts_with("Could not connect to gemini-live (")
            && rendered.ends_with("). Check your network and API key, then try again."),
        "unexpected C5 copy: {rendered}"
    );
    assert_eq!(transport.conn_count(), 0, "no connection object survives");
    assert_eq!(engine.phase(), Phase::Armed, "a failed start never arms");
    engine.close();
    assert_eq!(
        window_used(&gate, "minute"),
        Some(0),
        "no settle without a session"
    );
    assert_eq!(window_used(&gate, "day"), Some(0));
}

// --------------------- §8.1 driver half: exhaustion ----------------------

#[test]
fn reconnect_exhaustion_degrades_loudly_with_exactly_one_degraded_notice() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");
    // attempt 1 opens; attempts 2-4 fail → the budget is spent after three
    // scheduled reconnects (Python MAX_RECONNECTS semantics).
    let transport = FakeTransport::new();
    transport.script_opens(vec![
        Ok(()),
        Err(TransportFailure::Connect),
        Err(TransportFailure::Connect),
        Err(TransportFailure::Connect),
    ]);
    transport.script_conns(vec![vec![Err(TransportFailure::Closed)]]);
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);
    let (notices, sink) = degraded_log();
    engine.set_degraded_sink(sink);
    let (_log, emit) = emission_log();

    engine
        .start(gemini_config(true, Some(SENTINEL_KEY)), emit)
        .expect("the first connect succeeds");

    // Wait for BOTH the absorbing phase and the notice (set in the same turn).
    let degraded = wait_until(SETTLE_TIMEOUT, || {
        engine.phase() == Phase::Degraded && lock(&notices).len() == 1
    });
    assert!(
        degraded,
        "engine did not degrade: phase={:?}, notices={}",
        engine.phase(),
        lock(&notices).len()
    );

    // R5: exactly ONE notice, with the D6 copy and the right engine id.
    assert_eq!(lock(&notices).len(), 1, "the degraded sink fires once");
    let (kind, message, engine_id) = lock(&notices)[0].clone();
    assert_eq!(kind, NoticeKind::UnitError);
    assert_eq!(message, DEGRADED_MESSAGE);
    assert_eq!(engine_id, "gemini-live");

    // R1/R4: three scheduled reconnects at 500/1000/2000 ms (jitter 1.0),
    // every delay ≤ 2000 ms, and exactly 1 + 3 dial attempts in total.
    let sleeps = harness.sleeps();
    assert_eq!(sleeps, vec![500, 1_000, 2_000]);
    assert!(sleeps.iter().all(|ms| *ms <= 2_000), "backoff ceiling");
    assert_eq!(
        transport.open_count(),
        4,
        "initial dial + exactly MAX_RECONNECTS reconnects"
    );
    assert_eq!(
        transport.conn_count(),
        1,
        "only the first dial ever succeeded"
    );

    // Teardown settles ONCE and can never produce a second notice.
    harness.set_epoch(1_042);
    engine.close();
    assert_eq!(lock(&notices).len(), 1, "no notice after close either");
    assert_eq!(
        window_used(&gate, "minute"),
        Some(1),
        "one session dispatch"
    );
    assert_eq!(window_used(&gate, "day"), Some(42), "elapsed settled once");
}

// --------------------- §8.4 + Q2 quota -----------------------------------

#[test]
fn a_live_session_never_reserves_quota_and_settles_exactly_once() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");
    let transport = FakeTransport::new();
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);
    let (_log, emit) = emission_log();

    engine
        .start(gemini_config(true, Some(SENTINEL_KEY)), emit)
        .expect("armed session");
    assert_eq!(engine.phase(), Phase::Connecting);

    // Q2: streaming audio NEVER reserves or admits — zero ledger mutation
    // while the session runs (the chunked/local pair is the only reserving
    // path in the application layer).
    for _ in 0..5 {
        engine.push_audio(&[0_u8; 3_200]); // synthetic silence, memory only
    }
    assert_eq!(
        window_used(&gate, "minute"),
        Some(0),
        "push_audio must not run the pre-dispatch reserve"
    );
    assert_eq!(window_used(&gate, "day"), Some(0), "no day units reserved");

    // R2/Q2: the frames went to the in-memory transport, Setup came FIRST,
    // and nothing else in the process could have seen a byte.
    let sends = transport.first_conn().sends();
    assert_eq!(sends.len(), 6, "1 setup + 5 audio appends");
    assert!(matches!(sends[0], LiveCommand::Setup { resumption: None }));

    // Q3: settle at close = ONE dispatch marker (charge(0)) + vendor elapsed.
    harness.set_epoch(1_037);
    engine.close();
    assert_eq!(
        window_used(&gate, "minute"),
        Some(1),
        "exactly one dispatch"
    );
    assert_eq!(
        window_used(&gate, "day"),
        Some(37),
        "elapsed only, no +1 reserve"
    );

    // Q6: the second teardown (finish + abort may both reach it) is a no-op.
    harness.set_epoch(1_999);
    engine.close();
    assert_eq!(
        window_used(&gate, "minute"),
        Some(1),
        "settle is idempotent"
    );
    assert_eq!(window_used(&gate, "day"), Some(37), "no double billing");

    // Reconnects add nothing either (no reconnect happened on this session).
    assert!(harness.sleeps().is_empty());
}

#[test]
fn settle_elapsed_clamps_a_backwards_clock_and_local_live_settles_nothing() {
    // Q3 clamp: `max(0, end - start)` — a clock step backwards bills 0 s
    // but still records the ONE session dispatch.
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");
    let transport = FakeTransport::new();
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);
    engine
        .start(gemini_config(true, Some(SENTINEL_KEY)), silent_emit())
        .expect("armed session");
    harness.set_epoch(500); // started at 1000 → negative delta
    engine.close();
    assert_eq!(window_used(&gate, "minute"), Some(1));
    assert_eq!(
        window_used(&gate, "day"),
        Some(0),
        "negative elapsed clamps to 0"
    );

    // Q7: `local` live never settles (Python L419 guard) and is idempotent.
    let local_gate = harness.gate("local");
    settle_cloud_live_shared(&local_gate, 42);
    settle_cloud_live_shared(&local_gate, 99);
    assert_eq!(
        window_used(&local_gate, "day"),
        Some(0),
        "local settles nothing"
    );
    assert_eq!(
        window_used(&local_gate, "minute"),
        None,
        "the local profile has no dispatch window at all"
    );
}

#[test]
fn the_live_use_cases_never_reference_the_pre_dispatch_reserve_pair() {
    // Q2 is ALSO enforced statically: the reviewer who sees "no reserve" in
    // the live path finds this row instead of a hidden call.
    let usecases = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("usecases");
    for file in ["live_cloud_engine.rs", "live_local_engine.rs"] {
        let source = fs::read_to_string(usecases.join(file)).expect("readable source");
        assert!(
            !source.contains("reserve_shared"),
            "{file} must never call reserve_shared (Q2)"
        );
        assert!(
            !source.contains(".reserve("),
            "{file} must never call QuotaGate::reserve (Q2)"
        );
        assert!(
            !source.contains("check_admission"),
            "{file} must not run segment-mode admission (Python parity note §5)"
        );
    }
    // The divergence guard row itself lives beside the settle it points at.
    let gate_source = fs::read_to_string(usecases.join("quota_gate.rs")).expect("readable source");
    assert!(
        gate_source.contains("Q2 divergence guard"),
        "the Q2 row must stay findable for reviewers"
    );
    let cloud_source =
        fs::read_to_string(usecases.join("live_cloud_engine.rs")).expect("readable source");
    assert!(
        cloud_source.contains("settle_cloud_live_shared"),
        "the ONLY live quota mutation is the settle"
    );
}

// --------------------- §8.5 driver half: U6 / M2 -------------------------

#[test]
fn only_finalized_text_emits_and_no_emission_survives_close() {
    let harness = Harness::new();
    let gate = harness.gate("gemini-live");
    let transport = FakeTransport::new();
    // One reader consumes these IN ORDER; the last final proves the earlier
    // interim/delta/empty/error frames were processed and emitted nothing.
    transport.script_conns(vec![vec![
        Ok(LiveServerEvent::Final {
            text: "first phrase".to_owned(),
            item_id: None,
        }),
        Ok(LiveServerEvent::Interim),
        Ok(LiveServerEvent::Delta),
        Ok(LiveServerEvent::Final {
            text: "   ".to_owned(),
            item_id: None,
        }),
        Ok(LiveServerEvent::ErrorFrame { code: Some(429) }),
        Ok(LiveServerEvent::GoAway),
        Ok(LiveServerEvent::TranscriptionFailed {
            item_id: "item-x".to_owned(),
        }),
        Ok(LiveServerEvent::Final {
            text: "second phrase".to_owned(),
            item_id: None,
        }),
    ]]);
    let mut engine = engine_for("gemini-live", Some(transport.clone()), &gate, &harness);
    let (log, emit) = emission_log();
    engine
        .start(gemini_config(true, Some(SENTINEL_KEY)), emit)
        .expect("armed session");

    let seen = wait_until(SETTLE_TIMEOUT, || emission_texts(&log).len() == 2);
    assert!(
        seen,
        "expected exactly two finalized emissions, saw {:?}",
        emission_texts(&log)
    );
    assert_eq!(
        emission_texts(&log),
        vec!["first phrase".to_owned(), "second phrase".to_owned()],
        "interim, deltas, empty finals, error frames, GoAway and failed turns never emit (U6/D11)"
    );
    assert!(all_final(&log), "every live emission carries is_final=true");

    // M2: teardown clears the emit callback and joins the reader, so the
    // emission set observed after `close()` is frozen forever.
    engine.close();
    let after_close = emission_texts(&log);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(
        emission_texts(&log),
        after_close,
        "no late emission may appear after close returned"
    );
    assert!(
        transport.first_conn().closed(),
        "the connection was torn down"
    );
}
