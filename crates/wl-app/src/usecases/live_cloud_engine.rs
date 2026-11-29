//! Cloud live engine — Python `LiveCloudEngine` mirror (live_cloud_engine py):
//! bounded reconnect with fresh setup per attempt, Gemini resumption rollover,
//! U6 confirmed-only emission (plan rust-rewrite-phase17-live step 17.2; a6-live §3/§4).
//!
//! §7 sync-only: state in [`CloudShared`] behind ONE `Mutex` (Python `self._lock`);
//! caller threads run `start`/`push_audio`/`flush`/`close` (`&mut self`) while ONE
//! reader thread owns `recv` + the backoff sleep. M2: `close` clears emit under
//! the lock BEFORE the bounded join (R7). Q2: NO pre-dispatch reserve — the only
//! live quota mutation is the settle in `close` (Q3/Q4, `started_at` seam).

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};

use wl_domain::live::{
    CloudMachine, LiveCommand, LiveEffect, LiveEvent, Phase, TransportFailure, CONNECT_TIMEOUT_S,
    FLUSH_WAIT_S,
};

use crate::ports::live_stream::{
    bounded_thread_join, isolate_callback, wait_until, DegradedSink, EmitFn, LiveEngineConfig,
    LiveSeams, LiveStreamEngine,
};
use crate::ports::live_transport::{AuthHeader, LiveConnection, LiveEndpoint, LiveTransportPort};

use super::live_error::{cloud_preflight, LiveStartError, DEGRADED_MESSAGE, START_FAILED_MESSAGE};
use super::quota_gate::{settle_cloud_live_shared, SharedQuotaGate};

/// Driver state (D11: NO `Debug` — `key` can never be rendered).
#[derive(Default)]
struct CloudState {
    machine: Option<CloudMachine>,
    conn: Option<Arc<dyn LiveConnection>>,
    emit: Option<EmitFn>,
    degraded: Option<DegradedSink>,
    key: String,
}

/// Shared engine core — reachable from BOTH the caller threads and the reader.
struct CloudShared {
    engine_id: String,
    transport: Option<Arc<dyn LiveTransportPort>>,
    seams: LiveSeams,
    state: Mutex<CloudState>,
    cond: Condvar,
}

impl CloudShared {
    /// §7 `into_inner` poisoning — every mutation is a whole reducer step.
    fn lock(&self) -> MutexGuard<'_, CloudState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> u64 {
        (self.seams.clock)()
    }

    /// One step with INJECTED `now`/`jitter` (plan: no clock in the domain).
    fn step(&self, event: LiveEvent) -> Vec<LiveEffect> {
        let mut state = self.lock();
        match state.machine.as_mut() {
            Some(machine) => machine.step(event, self.now(), (self.seams.jitter)()),
            None => Vec::new(),
        }
    }

    /// Take and close the current connection (teardown never raises).
    fn drop_conn(&self) {
        if let Some(conn) = { self.lock().conn.take() } {
            conn.close();
        }
    }

    /// Send on the CURRENT socket (no socket ⇒ `Unavailable`); never raises.
    fn send(&self, command: LiveCommand) -> Result<(), TransportFailure> {
        match self.lock().conn.as_ref() {
            Some(conn) => conn.send(command),
            None => Err(TransportFailure::Unavailable),
        }
    }

    /// `OpenConnection`: ONE bounded dial (C5 timeout) + redacting auth (D9).
    fn open_connection(&self) -> Result<(), TransportFailure> {
        let (kind, key) = {
            let state = self.lock();
            match state.machine.as_ref() {
                Some(machine) => (machine.engine(), state.key.clone()),
                None => return Err(TransportFailure::Unavailable),
            }
        };
        let transport = self
            .transport
            .as_ref()
            .ok_or(TransportFailure::Unavailable)?;
        let conn = transport.open(
            LiveEndpoint::for_engine(kind),
            AuthHeader::for_engine(kind, &key),
            (CONNECT_TIMEOUT_S * 1000.0) as u64,
        )?;
        if let Some(previous) = { self.lock().conn.replace(Arc::from(conn)) } {
            previous.close();
        }
        Ok(())
    }

    /// Execute an effect batch in order under the RECONNECT policy: a
    /// connect/send failure feeds `OpenFailed` into the budget and voids the
    /// rest of the batch (Python never sends Setup after a failed open, L192-195).
    /// Returns the FIRST failure so `start` applies C5 typing (L101-112).
    fn apply(&self, effects: Vec<LiveEffect>) -> Option<TransportFailure> {
        let mut queue: VecDeque<LiveEffect> = effects.into();
        let mut first = None;
        while let Some(effect) = queue.pop_front() {
            let failure = match effect {
                LiveEffect::OpenConnection => self.open_connection().err(),
                LiveEffect::Send(command) => self.send(command).err(),
                LiveEffect::EmitConfirmed(emission) => {
                    // Clone under the lock (M2: cleared emit ⇒ silent), call outside.
                    if let Some(emit) = { self.lock().emit.clone() } {
                        isolate_callback(move || emit(emission));
                    }
                    None
                }
                LiveEffect::EmitNotice(kind) => {
                    // Taken ONCE (Python L272 NULLs the sink — R5 belt).
                    let sink = { self.lock().degraded.take() };
                    if let Some(sink) = sink {
                        let engine_id = self.engine_id.clone();
                        isolate_callback(move || sink(kind, DEGRADED_MESSAGE, &engine_id));
                    }
                    None
                }
                LiveEffect::CloseConnection => {
                    self.drop_conn();
                    None
                }
                // Delay lives in `machine.reconnect_delay` (R4) — reader sleeps it.
                LiveEffect::ScheduleReconnect { .. } | LiveEffect::WakeFlush => {
                    self.cond.notify_all();
                    None
                }
            };
            if let Some(failure) = failure {
                // `OpenConnection` implies no live socket (the reducer emits it
                // only from Armed/ReconnectWait), so drop_conn is a no-op there.
                self.drop_conn();
                let recovery = self.step(LiveEvent::OpenFailed(failure));
                queue.clear();
                queue.extend(recovery);
                first.get_or_insert(failure);
            }
        }
        first
    }
}

/// Python `_reader_loop` (L232-263): one thread owns `recv` + the backoff sleep,
/// each iteration isolated like Python's per-iteration `try/except`.
fn reader_loop(shared: Arc<CloudShared>, exit: mpsc::Sender<()>) {
    loop {
        if !catch_unwind(AssertUnwindSafe(|| reader_iteration(&shared))).unwrap_or(true) {
            break;
        }
    }
    let _ = exit.send(()); // a dropped receiver just means the engine is gone
}

/// One reader iteration; `false` ends the loop (Python L240-242).
fn reader_iteration(shared: &CloudShared) -> bool {
    let phase = { shared.lock().machine.as_ref().map(CloudMachine::phase) };
    match phase {
        None | Some(Phase::Armed) | Some(Phase::Closed) | Some(Phase::Degraded) => false,
        Some(Phase::ReconnectWait) => {
            // Reader-owned backoff sleep (R4) OUTSIDE the lock so close()
            // stays unblocked; Close during the wait cancels it (M2) — the
            // elapsed event then hits a Closed reducer (N1).
            let delay = shared
                .lock()
                .machine
                .as_ref()
                .and_then(CloudMachine::reconnect_delay)
                .unwrap_or(0);
            (shared.seams.sleep)(delay);
            shared.apply(shared.step(LiveEvent::ReconnectElapsed));
            true
        }
        Some(Phase::Connecting) | Some(Phase::Streaming) => {
            // recv OUTSIDE the state lock (Python L241-244): push/flush never
            // block behind a read; missing socket ⇒ recover, not spin.
            let conn = { shared.lock().conn.clone() };
            let Some(conn) = conn else {
                shared.apply(shared.step(LiveEvent::RecvClosed));
                return true;
            };
            match conn.recv() {
                Ok(event) => shared.apply(shared.step(LiveEvent::Server(event))),
                // R6: a read timeout is NOT a disconnect (Python L246-247).
                Err(TransportFailure::Idle) => shared.apply(shared.step(LiveEvent::RecvIdle)),
                Err(_) => {
                    shared.drop_conn(); // Python L248-252: drop first, recover
                    shared.apply(shared.step(LiveEvent::RecvClosed))
                }
            };
            true
        }
    }
}

/// Live cloud engine (`LiveStreamEngine`) — one per recording (Python builds
/// a fresh one at every start, L117). `started_at` is the Q3 settle seam: set
/// when start SUCCEEDS, so `None` ⇔ Python's `snapshot is None` (L419) guard.
pub struct LiveCloudEngine {
    shared: Arc<CloudShared>,
    quota: SharedQuotaGate,
    reader: Option<JoinHandle<()>>,
    exit: Option<Receiver<()>>,
    started_at: Option<i64>,
}

impl LiveCloudEngine {
    /// Python `LiveCloudEngine(engine_id, ws_factory, clock, sleep)` (L84-86);
    /// seams EXPLICIT so tests inject fake time (prod passes `default()`).
    pub fn new(
        engine_id: &str,
        transport: Option<Arc<dyn LiveTransportPort>>,
        quota: SharedQuotaGate,
        seams: LiveSeams,
    ) -> Self {
        let shared = CloudShared {
            engine_id: engine_id.to_owned(),
            transport,
            seams,
            state: Mutex::new(CloudState::default()),
            cond: Condvar::new(),
        };
        Self {
            shared: Arc::new(shared),
            quota,
            reader: None,
            exit: None,
            started_at: None,
        }
    }

    /// D6 wiring: set BEFORE `start` (Python's `degraded_sink`, L248-250).
    pub fn set_degraded_sink(&self, sink: DegradedSink) {
        self.shared.lock().degraded = Some(sink);
    }

    /// §8.3 observability: a never-armed engine reports [`Phase::Armed`].
    pub fn phase(&self) -> Phase {
        self.shared
            .lock()
            .machine
            .as_ref()
            .map_or(Phase::Armed, CloudMachine::phase)
    }
}

impl LiveStreamEngine for LiveCloudEngine {
    fn start(&mut self, config: LiveEngineConfig, emit: EmitFn) -> Result<(), LiveStartError> {
        // §6 C1→C4 in Python order, BEFORE any connection (L383-401).
        let (kind, key) = cloud_preflight(
            &self.shared.engine_id,
            &config,
            self.shared.transport.as_ref(),
        )?;
        {
            let mut state = self.shared.lock();
            let running = state
                .machine
                .as_ref()
                .map_or(Phase::Armed, CloudMachine::phase);
            if !matches!(running, Phase::Armed | Phase::Closed) {
                return Ok(()); // idempotent while running (Python L103)
            }
            // A closed/interrupted engine re-arms with a FRESH machine — one
            // engine per recording (Python L117): state never crosses takes.
            state.machine = Some(CloudMachine::new(kind));
            state.key = key.trim().to_owned(); // Python L106 `.strip()` — kept for reconnects
        }
        // Armed → Connecting; a failed row 1 = typed `Network`, never armed (C5).
        let effects = self.shared.step(LiveEvent::StartSucceeded);
        if let Some(failure) = self.shared.apply(effects) {
            self.shared.lock().machine = None; // C5: never armed (Python L103)
            return Err(LiveStartError::Network {
                engine: kind,
                failure,
            });
        }
        self.shared.lock().emit = Some(emit);
        self.started_at = Some((self.shared.seams.epoch)());
        let (tx, rx) = mpsc::channel();
        let handle = Builder::new()
            .name("cloud-live-reader".into()) // Python L115
            .spawn({
                let shared = Arc::clone(&self.shared);
                move || reader_loop(shared, tx)
            })
            .map_err(|_| {
                // Spawn failed: disarm fully (nothing observed, nothing leaked).
                let mut state = self.shared.lock();
                (state.machine, state.emit) = (None, None);
                drop(state);
                self.shared.drop_conn();
                self.started_at = None;
                LiveStartError::EngineUnavailable {
                    message: START_FAILED_MESSAGE,
                    reason: "reader thread spawn failed",
                }
            })?;
        self.reader = Some(handle);
        self.exit = Some(rx);
        Ok(())
    }

    fn push_audio(&mut self, pcm16: &[u8]) {
        if pcm16.is_empty() {
            return;
        } // Python L119
        let effects = {
            let mut state = self.shared.lock();
            if state.machine.is_none() {
                return;
            } // NotStarted guard (§8.3)
              // Send INLINE (Python L119-132): no socket ⇒ silent drop, a dead
              // socket ⇒ drop it (the reader then owns recovery).
            let command = LiveCommand::AudioAppend {
                pcm16: pcm16.to_vec(),
            };
            let send_failed = state
                .conn
                .as_ref()
                .is_some_and(|conn| conn.send(command).is_err());
            let Some(machine) = state.machine.as_mut() else {
                return;
            };
            machine.note_audio_appended(pcm16.len());
            if send_failed {
                machine.step(
                    LiveEvent::SendFailed,
                    self.shared.now(),
                    (self.shared.seams.jitter)(),
                )
            } else {
                Vec::new()
            }
        };
        self.shared.apply(effects); // [CloseConnection, ScheduleReconnect] (§3.1)
    }

    fn flush(&mut self) {
        let mut state = self.shared.lock();
        // Guards + plan under ONE lock (Python L137-141); all three no-op out.
        let plan = {
            let Some(machine) = state.machine.as_ref() else {
                return;
            }; // NotStarted (§8.3)
            if !machine.connected() || state.conn.is_none() {
                return;
            } // dead / no socket
            let Some(plan) = machine.flush_target() else {
                return;
            }; // not in flight (§3.2)
            plan
        };
        let now = self.shared.now();
        let effects = match state.machine.as_mut() {
            Some(machine) => machine.step(LiveEvent::Flush, now, (self.shared.seams.jitter)()),
            None => return,
        };
        drop(state);
        // step(Flush) yields exactly [Send(cmd)] (§3.1); a dead socket means
        // the reader owns recovery (Python L148-149).
        let Some(LiveEffect::Send(command)) = effects.into_iter().next() else {
            return;
        };
        if self.shared.send(command).is_err() {
            return;
        }
        // Bounded wait (§3.2): completion, close, degradation, or timeout.
        let until = self.shared.now() + (FLUSH_WAIT_S * 1000.0) as u64;
        let ready = |state: &CloudState| match state.machine.as_ref() {
            Some(machine) => {
                matches!(machine.phase(), Phase::Closed | Phase::Degraded)
                    || machine.flush_done(plan.0, plan.1)
            }
            None => true,
        };
        wait_until(
            &self.shared.cond,
            self.shared.lock(),
            &self.shared.seams.clock,
            until,
            ready,
        );
    }

    fn close(&mut self) {
        // Q3/Q4: settle FIRST — Python finish/abort settle BEFORE the engine
        // closes (L823-824 / L315-316); `close()` IS the finish/abort hook.
        if let Some(started_at) = self.started_at {
            let elapsed = ((self.shared.seams.epoch)() - started_at).max(0);
            settle_cloud_live_shared(&self.quota, elapsed);
            self.started_at = None; // Q6: settle at most ONCE per engine
        }
        let effects = {
            let mut state = self.shared.lock();
            state.emit = None; // M2: callback dropped BEFORE the join
            let effects = state.machine.as_mut().map_or_else(Vec::new, |machine| {
                machine.step(
                    LiveEvent::Close,
                    self.shared.now(),
                    (self.shared.seams.jitter)(),
                )
            });
            self.shared.cond.notify_all(); // wake flush waiters (Python L173)
            effects
        };
        self.shared.apply(effects); // CloseConnection → pending recv unblocks
        if let (Some(exit), Some(handle)) = (self.exit.take(), self.reader.take()) {
            bounded_thread_join(exit, handle); // R7 (Python L177-178)
        }
    }
}
