//! Inbound live-session port + engine contract (proposal a6-live §7; plan
//! rust-rewrite-phase17-live, step 17.2).
//!
//! WHY here: `wl-app` stays sync-only (§7) — clock/sleep/RNG arrive as
//! `Arc<dyn Fn…>` seams exactly like `quota_gate::Clock`, so tests inject
//! deterministic time and jitter and no adapter, async runtime, or logger
//! leaks into the use cases (D11: no payload renders through these types).
//!
//! Layering note: this is an INBOUND port (the session drives it, the use
//! cases implement it), so it may name the application's `LiveStartError`.
//! The OUTBOUND ports (`live_transport`, `live_decoder`) are implemented by
//! adapters and must never name a use-case type (hexagonal direction).

use std::collections::BTreeMap;
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, MutexGuard};
use std::thread::{sleep, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wl_domain::dictation::EmissionOut;
use wl_domain::live::{NoticeKind, CLOSE_JOIN_S};

use crate::usecases::live_error::LiveStartError;

/// Session emission sink (Python `Callable[[EmissionOut], None]`): shared
/// with the driver thread, so `Send + Sync` is required.
pub type EmitFn = Arc<dyn Fn(EmissionOut) + Send + Sync>;

/// D6 degraded sink (Python `_add_notice(kind, detail, engine_id=…)`): the
/// domain effect carries ONLY [`NoticeKind`] (D11) — the driver supplies the
/// `live_error::DEGRADED_MESSAGE` copy and the engine id.
pub type DegradedSink = Arc<dyn Fn(NoticeKind, &str, &str) + Send + Sync>;

/// Monotonic-style millisecond tick (Python `time.monotonic` mirror) —
/// drives flush deadlines and the reducer's injected `now`.
pub type LiveClock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Backoff sleeper (Python `time.sleep`), milliseconds.
pub type LiveSleeper = Arc<dyn Fn(u64) + Send + Sync>;

/// R4 jitter draw in `[0.5, 1.5)` (Python `random.uniform(0.5, 1.5)`).
pub type LiveJitter = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Epoch-SECONDS seam for Q3 settlement — structurally identical to
/// `quota_gate::Clock` (same `Arc<dyn Fn() -> i64 + Send + Sync>` type, so
/// the two are interchangeable); aliased here so a port never imports a use
/// case (hexagonal direction: usecases → ports).
pub type EpochClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Injected driver seams (§7: "Clock/Sleep/RNG are injected seams"). `clock`
/// drives flush deadlines + reducer `now`, `sleep` the reconnect backoff,
/// `jitter` the R4 draw, `epoch` the Q3 settle arithmetic. Tests replace any
/// field for deterministic timing; `Default` mirrors Python's
/// `time.monotonic` / `time.sleep` / `random.uniform` / `time.time`.
pub struct LiveSeams {
    pub clock: LiveClock,
    pub sleep: LiveSleeper,
    pub jitter: LiveJitter,
    pub epoch: EpochClock,
}

impl Default for LiveSeams {
    fn default() -> Self {
        Self {
            clock: system_clock(),
            sleep: system_sleep(),
            jitter: system_jitter(),
            epoch: system_epoch(),
        }
    }
}

/// System tick: `Instant`-based monotonic milliseconds (never wall time, so
/// a clock step cannot shorten or extend a flush deadline).
pub(crate) fn system_clock() -> LiveClock {
    let base = Instant::now();
    Arc::new(move || base.elapsed().as_millis() as u64)
}

fn system_sleep() -> LiveSleeper {
    Arc::new(|ms| sleep(Duration::from_millis(ms)))
}

/// Decorrelation only, NOT security: the workspace dependency list pins no
/// `rand` crate (cooldown-frozen), and Python uses `random.uniform` for the
/// same non-crypto purpose (L287). Sub-second nanos map onto `[0.5, 1.5)`.
fn system_jitter() -> LiveJitter {
    Arc::new(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        0.5 + f64::from(nanos % 1_000_000) / 1_000_000.0
    })
}

fn system_epoch() -> EpochClock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    })
}

/// The engine's INPUT projection of Python's `SessionConfig` (D10 seam —
/// exactly the fields live `start` reads; the session resolves everything
/// else at snapshot time, `build_session_config` L187).
#[derive(Clone, PartialEq, Eq)]
pub struct LiveEngineConfig {
    /// Local tier only (`auto | fast | standard`) — the cloud driver ignores
    /// it; the local driver resolves it through `policy::live_model_id`.
    pub model_size: String,
    /// U2 fail-closed literal (M20): the cloud driver gates Gemini consent
    /// on it BEFORE any connection; the local driver ignores it.
    pub gemini_enabled: bool,
    /// Decrypted least-privilege keys (A3 s2.2) — D11: NEVER printed; the
    /// manual `Debug` redacts the whole map (Python `SessionConfig.api_keys`
    /// is `repr=False`, L164).
    pub api_keys: BTreeMap<String, String>,
}

impl fmt::Debug for LiveEngineConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LiveEngineConfig")
            .field("model_size", &self.model_size)
            .field("gemini_enabled", &self.gemini_enabled)
            .field("api_keys", &"<redacted>")
            .finish()
    }
}

/// The `LiveStreamEngine` protocol (dictation_types L326-335 mirror): one
/// session-scoped live engine — `start` is the ONLY fallible call (the C1–C6
/// fail-closed gates); `push_audio`/`flush`/`close` are total and bounded
/// (Python parity: they never raise; degraded paths go through the sink).
pub trait LiveStreamEngine {
    /// Arm the engine (idempotent while running, Python L103/L120).
    fn start(&mut self, config: LiveEngineConfig, emit: EmitFn) -> Result<(), LiveStartError>;
    /// One capture block up (D10, memory only); empty = no-op (L119/L135).
    fn push_audio(&mut self, pcm16: &[u8]);
    /// Bounded confirm-all (§3.2: cloud `FLUSH_WAIT_S`, local
    /// `FLUSH_TIMEOUT_S`) — returns on completion, timeout, or close.
    fn flush(&mut self);
    /// Idempotent teardown: settles cloud quota (Q3/Q4), drops the emit
    /// callback (M2), joins the driver thread (R7).
    fn close(&mut self);
}

/// Python wraps emit/sink callbacks in `try/except` (L277-278, L347-348):
/// a callback defect must never kill the driver thread. The panic PAYLOAD is
/// dropped unrendered (D11 — it could carry anything).
pub(crate) fn isolate_callback(callback: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(callback));
}

/// Bounded §3.2 wait shared by both engines: loops until `ready(state)` or
/// the INJECTED clock passes `deadline_ms` (Python's flush loops, L151-166 /
/// L152-158). Timeout returns silently — Python logs numbers-only and
/// wl-app carries no logger (D11 holds trivially). Poisoning handled
/// `into_inner`-style (§7, no `unwrap`).
pub(crate) fn wait_until<S>(
    cond: &Condvar,
    mut guard: MutexGuard<'_, S>,
    clock: &LiveClock,
    deadline_ms: u64,
    ready: impl Fn(&S) -> bool,
) {
    loop {
        if ready(&guard) {
            return;
        }
        let remaining = deadline_ms.saturating_sub(clock());
        if remaining == 0 {
            return;
        }
        guard = match cond.wait_timeout(guard, Duration::from_millis(remaining)) {
            Ok((guard, _)) => guard,
            Err(poisoned) => poisoned.into_inner().0,
        };
    }
}

/// R7 bounded join (Python `thread.join(CLOSE_JOIN_S)` L177-178): reap the
/// worker after its exit signal; on timeout the handle is DROPPED (detached)
/// so teardown stays bounded even if a transport's `recv` ignores `close()`.
/// `emit` is already cleared under the lock before this runs (M2), so a
/// detached worker can never deliver a late emission.
pub(crate) fn bounded_thread_join(exit: Receiver<()>, handle: JoinHandle<()>) {
    let reaped = !matches!(
        exit.recv_timeout(Duration::from_secs_f64(CLOSE_JOIN_S)),
        Err(RecvTimeoutError::Timeout)
    );
    if reaped {
        if let Err(payload) = handle.join() {
            // The worker isolates callback/adapter panics per iteration
            // (Python L262-263); a payload escaping that guard is a real
            // defect — resume it rather than swallow it (clean-code §12).
            std::panic::resume_unwind(payload);
        }
    }
}
