//! Local live engine — Python `LiveLocalEngine` mirror (live_local_engine
//! py): LA-2 confirm-only streaming over an injected word-timed decoder
//! (plan rust-rewrite-phase17-live, step 17.2; proposal a6-live §3.3).
//!
//! Threading (§7, sync-only): [`LocalShared`] holds the state, a `Condvar`,
//! and the clock — reachable from the caller threads and ONE decode thread
//! (Python's `la2-decode` L129). The cadence is a CONDITION-driven timer:
//! no blind sleeps (D12) — and the decode itself runs OUTSIDE the state lock
//! (D12 hazard, Python L196-197).
//!
//! R8: this engine has NO reconnect/degraded phases — `Close` is absorbing.
//! Q7: local live settles NOTHING (no ledger is held here); the gate's
//! engine-id guard mirrors Python's `_settle_live_quota` local no-op (L419)
//! for the session-level caller.
//!
//! C1 for the LA-2 driver is structural: the session constructs it only for
//! `live_engine == "local"` (Python L196-198), and the cloud driver
//! re-validates its own id at start (Phase 1 has no session preflight yet).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use wl_domain::live::{live_model_id, La2State, FLUSH_TIMEOUT_S};
use wl_domain::pcm::pcm16_to_samples;

use crate::ports::live_decoder::LiveDecoderPort;
use crate::ports::live_stream::{
    bounded_thread_join, isolate_callback, system_clock, EmitFn, LiveClock, LiveEngineConfig,
    LiveStreamEngine,
};
use crate::ports::AsrFailure;

use super::live_error::{LiveStartError, LOCAL_BACKEND_MESSAGE, START_FAILED_MESSAGE};
use super::local_engine::capability_probe;

/// Driver-private state (D11: no `Debug`, nothing sensitive anyway).
#[derive(Default)]
struct LocalState {
    la2: La2State,
    running: bool,
    emit: Option<EmitFn>,
    flush_request: u64,
    flush_done: u64,
}

/// Shared engine core (Python's `_cond` + fields) — caller threads and the
/// decode thread synchronize here.
struct LocalShared {
    state: Mutex<LocalState>,
    cond: Condvar,
    clock: LiveClock,
}

impl LocalShared {
    fn lock(&self) -> MutexGuard<'_, LocalState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Local live engine (`dictation_types::LiveStreamEngine` impl).
pub struct LiveLocalEngine {
    decoder: Option<Arc<dyn LiveDecoderPort>>,
    shared: Arc<LocalShared>,
    reader: Option<JoinHandle<()>>,
    exit: Option<Receiver<()>>,
}

impl LiveLocalEngine {
    /// Python `LiveLocalEngine(decoder=…)`: an injected adapter, SYSTEM
    /// clock. Absence fails closed at `start` (C6) — Phase 1 has no default
    /// adapter and never builds one (D7: no download, no panic path).
    pub fn new(decoder: Option<Arc<dyn LiveDecoderPort>>) -> Self {
        Self::with_clock(decoder, system_clock())
    }

    /// Injectable clock for deterministic flush/cadence tests (§8.5/§8.6).
    pub fn with_clock(decoder: Option<Arc<dyn LiveDecoderPort>>, clock: LiveClock) -> Self {
        Self {
            decoder,
            shared: Arc::new(LocalShared {
                state: Mutex::new(LocalState::default()),
                cond: Condvar::new(),
                clock,
            }),
            reader: None,
            exit: None,
        }
    }

    /// Current adaptive cadence in seconds (D12 observability — Python
    /// `decode_interval` property, L110-113).
    pub fn decode_interval(&self) -> f64 {
        self.shared.lock().la2.interval()
    }
}

impl LiveStreamEngine for LiveLocalEngine {
    fn start(&mut self, config: LiveEngineConfig, emit: EmitFn) -> Result<(), LiveStartError> {
        if self.shared.lock().running {
            return Ok(()); // idempotent (Python L120-121)
        }
        // C6a: no decoder → typed unavailable, nothing armed (Python builds
        // LocalEngine lazily L122-123; Phase 1 has no default adapter).
        let decoder = self
            .decoder
            .as_ref()
            .ok_or(LiveStartError::EngineUnavailable {
                message: LOCAL_BACKEND_MESSAGE,
                reason: "local decoder not installed",
            })?;
        // C6b: D12 tier (base/small ONLY) + readiness THROUGH the adapter —
        // Python `_require_local_model` + `decoder.start` (L141-167); this
        // path NEVER downloads (D7), it only probes.
        let (capable, _reason) = capability_probe();
        let model_id = live_model_id(&config.model_size, capable);
        decoder.start(model_id).map_err(|failure| match failure {
            AsrFailure::ModelMissing => LiveStartError::ModelNotDownloaded {
                model_id: model_id.to_owned(),
            },
            AsrFailure::BackendUnavailable => LiveStartError::EngineUnavailable {
                message: LOCAL_BACKEND_MESSAGE,
                reason: "local backend unavailable",
            },
            AsrFailure::BadSampleRate => LiveStartError::EngineUnavailable {
                message: LOCAL_BACKEND_MESSAGE,
                reason: "bad sample rate",
            },
        })?;
        // Arm, then spawn the decode thread (Python L126-130).
        {
            let mut state = self.shared.lock();
            state.emit = Some(emit);
            state.running = true;
        }
        let (tx, rx) = mpsc::channel();
        let handle = Builder::new()
            .name("la2-decode".into()) // Python L129
            .spawn({
                let shared = Arc::clone(&self.shared);
                let decoder = Arc::clone(decoder);
                move || decode_loop(shared, decoder, tx)
            })
            .map_err(|_| {
                let mut state = self.shared.lock();
                state.running = false;
                state.emit = None;
                LiveStartError::EngineUnavailable {
                    message: START_FAILED_MESSAGE,
                    reason: "decode thread spawn failed",
                }
            })?;
        self.reader = Some(handle);
        self.exit = Some(rx);
        Ok(())
    }

    fn push_audio(&mut self, pcm16: &[u8]) {
        if pcm16.is_empty() {
            return; // Python L135
        }
        let mut state = self.shared.lock();
        if !state.running {
            return; // NotStarted guard (§8.3) + Python L137
        }
        state.la2.push(pcm16); // append only — the feeder NEVER blocks (L138)
        self.shared.cond.notify_all(); // wake the cadence wait (L139)
    }

    fn flush(&mut self) {
        let want = {
            let mut state = self.shared.lock();
            if !state.running {
                return; // Python L146-147
            }
            state.flush_request += 1;
            let want = state.flush_request;
            self.shared.cond.notify_all(); // signal confirm-all (L151)
            want
        };
        // Bounded confirm-all (§3.2: FLUSH_TIMEOUT_S; Python L152-158) —
        // returns only when flush_done covers this request, i.e. AFTER the
        // final emission was delivered (the bump follows the emit).
        let deadline = (self.shared.clock)() + (FLUSH_TIMEOUT_S * 1000.0) as u64;
        let mut state = self.shared.lock();
        loop {
            if state.flush_done >= want {
                return;
            }
            if !state.running {
                return; // closed mid-wait
            }
            let remaining = deadline.saturating_sub((self.shared.clock)());
            if remaining == 0 {
                // Bounded timeout — Python logs numbers-only; wl-app has no
                // logger to carry them (D11 holds trivially).
                return;
            }
            state = match self
                .shared
                .cond
                .wait_timeout(state, Duration::from_millis(remaining))
            {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    fn close(&mut self) {
        // Python L164-175: stop the loop → bounded join → release the
        // decoder → drop emit. M2: emit is cleared under the lock BEFORE the
        // join, and a decode that already holds the lock finishes before
        // close() can proceed — nothing emits after close returns.
        {
            let mut state = self.shared.lock();
            state.emit = None;
            state.running = false;
            self.shared.cond.notify_all();
        }
        if let (Some(exit), Some(handle)) = (self.exit.take(), self.reader.take()) {
            bounded_thread_join(exit, handle); // R7 (Python L167-169)
        }
        // Last Arc drop runs the adapter teardown (Python `decoder.close()`
        // L170-174); a detached worker keeps its clone until it exits.
        self.decoder = None;
    }
}

/// Python `_loop` (L178-209): one thread owns confirm/emit work (emissions
/// are therefore strictly serialized). Exits when `running` flips false.
fn decode_loop(
    shared: Arc<LocalShared>,
    decoder: Arc<dyn LiveDecoderPort>,
    exit: mpsc::Sender<()>,
) {
    let mut due = {
        let state = shared.lock();
        (shared.clock)() + interval_ms(&state)
    };
    loop {
        // Python isolates decode (L224-226) and confirm (L201-204) with
        // try/except — an adapter defect kills neither the cadence nor the
        // flush waiter.
        let keep_going = catch_unwind(AssertUnwindSafe(|| {
            decode_iteration(&shared, &decoder, &mut due)
        }))
        .unwrap_or(true);
        if !keep_going {
            break;
        }
    }
    let _ = exit.send(());
}

fn interval_ms(state: &LocalState) -> u64 {
    (state.la2.interval() * 1000.0) as u64
}

/// One cadence/confirm iteration; `false` ends the decode loop.
fn decode_iteration(
    shared: &LocalShared,
    decoder: &Arc<dyn LiveDecoderPort>,
    due: &mut u64,
) -> bool {
    // 1) Wait for a confirm-all request, a DUE cadence with audio, or close
    //    (Python L181-195 — condition-driven, never a blind sleep).
    let (snapshot, confirm_all) = {
        let mut state = shared.lock();
        loop {
            if !state.running {
                return false; // Python L183-184
            }
            if state.flush_done < state.flush_request {
                break; // confirm-all pending (L187-188)
            }
            let now = (shared.clock)();
            if now >= *due {
                if !state.la2.tail_is_empty() {
                    break; // cadence due WITH audio (L192-193)
                }
                *due = now + interval_ms(&state); // idle: no cadence debt (L194)
            }
            if state.la2.tail_is_empty() {
                state = match shared.cond.wait(state) {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                }; // Python L195: timeout=None — wake on push/flush/close
            } else {
                let remaining = (*due - now).max(1);
                state = match shared
                    .cond
                    .wait_timeout(state, Duration::from_millis(remaining))
                {
                    Ok((guard, _)) => guard,
                    Err(poisoned) => poisoned.into_inner().0,
                };
            }
        }
        let confirm_all = state.flush_done < state.flush_request;
        (state.la2.snapshot(), confirm_all)
    };
    // 2) Decode OUTSIDE the lock (D12 hazard, Python L196-197). An error
    //    keeps the tail (Python L223-226); AsrFailure is payload-free (D11).
    let hyp = decoder
        .decode_words(&pcm16_to_samples(&snapshot))
        .unwrap_or_default();
    // 3) Confirm + deliver + wake — Python L198-208 runs emit UNDER the LA-2
    //    lock and bumps flush_done in `finally`, so flush returns only after
    //    the final emission is delivered (§3.2).
    let mut state = shared.lock();
    if !state.running {
        return false; // closed mid-decode → drop the result (M2, L199-200)
    }
    let rtf = decoder.estimated_rtf();
    if let Some(emission) = state.la2.advance(hyp, confirm_all, rtf) {
        let emit = state.emit.clone();
        if let Some(emit) = emit {
            isolate_callback(move || emit(emission));
        }
    }
    if confirm_all {
        state.flush_done = state.flush_request; // ALWAYS wake the flush waiter
    }
    shared.cond.notify_all();
    *due = (shared.clock)() + interval_ms(&state); // L209: interval re-read
    true
}
