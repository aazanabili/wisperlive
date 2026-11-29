//! Single-thread ordered emission typer (`typer_actor.py` parity).
//!
//! Enforces strict `emission_seq` ordering and the D3/D4/M2 injection gate:
//! abort/exiting check -> `focus_guard.check()` -> post-focus abort/exiting
//! re-check -> platform send -> `SpanRegistry::record_typed` (post-success
//! only). Focus loss pauses typing with backlog retained for resume or
//! clipboard preservation on `stop()`. Zero FFI and zero restore timers.

use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use wl_domain::EmissionOut;

use crate::error::{FocusLostError, InjectionError};
use crate::ports::{ForegroundPort, InjectorPort};

use super::focus_guard::FocusGuard;
use super::order_buffer::{lock_unpoison, ActorMsg, OrderBuffer};
use super::session_clipboard::OwnedSessionClipboard;
use super::span_registry::SpanRegistry;
use super::unicode::{send_unicode_text, tap_shift_left};

pub use super::order_buffer::{
    ActorClock, EmissionResult, ExitCheck, StatusSink, TyperActorDeps, MAX_GAP_SUBMISSIONS,
};

/// User-safe status copy surfaced when focus shifts away from the target window.
pub const FOCUS_PAUSED_MESSAGE: &str =
    "Typing paused: the target window changed. Re-focus it to resume; your text is kept.";
const STOP_JOIN_TIMEOUT: Duration = Duration::from_secs(3);

struct ActorCore<F: ForegroundPort + Send + Sync + 'static> {
    focus_guard: Arc<FocusGuard<F>>,
    injector: Arc<dyn InjectorPort + Send + Sync>,
    registry: Arc<SpanRegistry>,
    insertion_mode: String,
    clock: ActorClock,
    status: Option<StatusSink>,
    is_exiting: Option<ExitCheck>,
    poll_interval: Duration,
    aborted: AtomicBool,
    stopped: AtomicBool,
    typed_count: AtomicUsize,
    clipboard: Mutex<OwnedSessionClipboard>,
    queue: Mutex<OrderBuffer>,
    cond: Condvar,
}

impl<F: ForegroundPort + Send + Sync + 'static> ActorCore<F> {
    fn is_aborted_or_exiting(&self) -> bool {
        self.aborted.load(Ordering::SeqCst) || self.is_exiting.as_ref().is_some_and(|check| check())
    }

    fn notify_status(&self, message: &str) {
        if let Some(sink) = &self.status {
            let _ = catch_unwind(AssertUnwindSafe(|| sink(message)));
        }
    }

    fn send_platform_text(&self, text: &str) -> Result<(), InjectionError> {
        if self.injector.is_windows() {
            send_unicode_text(self.injector.as_ref(), text)
        } else {
            lock_unpoison(&self.clipboard).put_and_paste(text)
        }
    }

    fn guarded_emit(&self, emission: EmissionOut) -> Result<EmissionResult, FocusLostError> {
        if self.is_aborted_or_exiting() {
            return Ok(EmissionResult::Suppressed);
        }
        if let Err(err) = self.focus_guard.check() {
            lock_unpoison(&self.queue).on_focus_lost(emission);
            self.notify_status(FOCUS_PAUSED_MESSAGE);
            return Err(err);
        }
        if self.is_aborted_or_exiting() {
            return Ok(EmissionResult::Suppressed);
        }
        if let Err(err) = self.send_platform_text(&emission.text) {
            self.notify_status(&err.to_string());
            return Ok(EmissionResult::Suppressed);
        }
        self.registry.record_typed(
            emission.emission_seq,
            &emission.text,
            &self.insertion_mode,
            (self.clock)(),
        );
        self.typed_count.fetch_add(1, Ordering::SeqCst);
        Ok(EmissionResult::Typed)
    }

    fn flush_ready(&self) {
        loop {
            let next = lock_unpoison(&self.queue).pop_ready();
            let Some(emission) = next else {
                return;
            };
            match self.guarded_emit(emission) {
                Ok(result) => {
                    lock_unpoison(&self.queue).advance_expected(result == EmissionResult::Typed);
                }
                Err(FocusLostError) => return,
            }
        }
    }

    fn try_resume(&self) {
        let paused = !self.stopped.load(Ordering::SeqCst) && lock_unpoison(&self.queue).paused;
        if !paused || self.focus_guard.check().is_err() {
            return;
        }
        {
            let mut queue = lock_unpoison(&self.queue);
            if !queue.paused {
                return;
            }
            queue.replay_retained();
        }
        self.flush_ready();
    }
}

/// Session-scoped ordered typing actor (`typer_actor.py` parity).
pub struct TyperActor<F: ForegroundPort + Send + Sync + 'static> {
    core: Arc<ActorCore<F>>,
    worker: Mutex<Option<(JoinHandle<()>, mpsc::Receiver<()>)>>,
}

impl<F: ForegroundPort + Send + Sync + 'static> TyperActor<F> {
    /// Construct an inert actor; call [`Self::start`] to arm hook, clipboard, and worker.
    pub fn new(deps: TyperActorDeps<F>) -> Self {
        let mode = if deps.insertion_mode.trim().is_empty() {
            "insert".to_owned()
        } else {
            deps.insertion_mode
        };
        let core = Arc::new(ActorCore {
            focus_guard: deps.focus_guard,
            injector: deps.injector.clone(),
            registry: deps.registry,
            insertion_mode: mode,
            clock: deps.clock,
            status: deps.status,
            is_exiting: deps.is_exiting,
            poll_interval: deps.poll_interval.max(Duration::from_millis(1)),
            aborted: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            typed_count: AtomicUsize::new(0),
            clipboard: Mutex::new(OwnedSessionClipboard::new(
                deps.clipboard,
                deps.injector,
                deps.sleeper,
            )),
            queue: Mutex::new(OrderBuffer::new(deps.max_gap)),
            cond: Condvar::new(),
        });
        Self {
            core,
            worker: Mutex::new(None),
        }
    }

    /// Start key hook, capture clipboard once, and spawn `"dictation-typer"` (idempotent).
    pub fn start(&self) {
        let mut slot = lock_unpoison(&self.worker);
        if self.core.stopped.load(Ordering::SeqCst) || slot.is_some() {
            return;
        }
        self.core.focus_guard.start_key_hook();
        lock_unpoison(&self.core.clipboard).open();
        let (tx, rx) = mpsc::channel();
        let core = Arc::clone(&self.core);
        if let Ok(handle) = Builder::new()
            .name("dictation-typer".to_owned())
            .spawn(move || run_worker(core, tx))
        {
            *slot = Some((handle, rx));
        }
    }

    /// Enqueue an emission for ordered typing; returns `false` once stopped.
    pub fn submit(&self, emission: EmissionOut) -> bool {
        let mut queue = lock_unpoison(&self.core.queue);
        if self.core.stopped.load(Ordering::SeqCst) {
            return false;
        }
        queue.push_emit(emission);
        self.core.cond.notify_all();
        true
    }

    /// Hard stop for session abort: nothing types after this (M2).
    pub fn abort(&self) {
        self.core.aborted.store(true, Ordering::SeqCst);
        self.core.cond.notify_all();
    }

    /// Bounded teardown: join worker, restore clipboard once, preserve backlog
    /// via `copy_only` when not exiting, and stop the key hook (idempotent).
    pub fn stop(&self) {
        if self.core.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        lock_unpoison(&self.core.queue).push_stop();
        self.core.cond.notify_all();
        let worker = lock_unpoison(&self.worker).take();
        if let Some((handle, exit)) = worker {
            if !matches!(
                exit.recv_timeout(STOP_JOIN_TIMEOUT),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                let _ = handle.join();
            }
        }
        if !self.core.is_exiting.as_ref().is_some_and(|check| check()) {
            lock_unpoison(&self.core.clipboard).close();
            let retained = self.retained_texts();
            if !retained.is_empty() {
                let copy_res = lock_unpoison(&self.core.clipboard).copy_only(&retained.join(" "));
                if let Err(err) = copy_res {
                    self.core.notify_status(&err.to_string());
                }
            }
        }
        self.core.focus_guard.stop_key_hook();
    }

    /// Guarded single-emission path exposed for deterministic unit & session calls.
    pub fn guarded_emit(&self, emission: EmissionOut) -> Result<EmissionResult, FocusLostError> {
        self.core.guarded_emit(emission)
    }

    /// Direct synchronous typing for `polish_engine` replace path (M2-gated).
    pub fn type_text(&self, text: &str) -> Result<(), InjectionError> {
        if self.core.is_aborted_or_exiting() {
            return Ok(());
        }
        self.core.send_platform_text(text)
    }

    /// Select-back seam for `polish_engine` (`SHIFT+VK_LEFT`, M2-gated).
    pub fn tap_back(&self, count: i32) -> Result<(), InjectionError> {
        if self.core.is_aborted_or_exiting() {
            return Ok(());
        }
        tap_shift_left(self.core.injector.as_ref(), count)
    }

    pub fn typed_count(&self) -> usize {
        self.core.typed_count.load(Ordering::SeqCst)
    }

    pub fn typed_any(&self) -> bool {
        self.typed_count() > 0
    }

    pub fn is_paused(&self) -> bool {
        lock_unpoison(&self.core.queue).paused
    }

    pub fn dropped_duplicates(&self) -> usize {
        lock_unpoison(&self.core.queue).dropped_duplicates
    }

    pub fn dropped_lost(&self) -> usize {
        lock_unpoison(&self.core.queue).dropped_lost
    }

    pub fn retained_count(&self) -> usize {
        lock_unpoison(&self.core.queue).pending_total()
    }

    pub fn retained_texts(&self) -> Vec<String> {
        lock_unpoison(&self.core.queue).all_retained_texts()
    }

    pub fn registry(&self) -> &Arc<SpanRegistry> {
        &self.core.registry
    }

    pub fn focus_guard(&self) -> &Arc<FocusGuard<F>> {
        &self.core.focus_guard
    }

    pub fn paste_clipboard(&self, text: &str) -> Result<(), InjectionError> {
        if self.core.is_aborted_or_exiting() {
            return Ok(());
        }
        lock_unpoison(&self.core.clipboard).put_and_paste(text)
    }
}

impl<F: ForegroundPort + Send + Sync + 'static> fmt::Debug for TyperActor<F> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TyperActor")
            .field("typed_count", &self.typed_count())
            .field("paused", &self.is_paused())
            .field("aborted", &self.core.aborted.load(Ordering::SeqCst))
            .field("stopped", &self.core.stopped.load(Ordering::SeqCst))
            .field("retained_count", &self.retained_count())
            .finish()
    }
}

fn run_worker<F: ForegroundPort + Send + Sync + 'static>(
    core: Arc<ActorCore<F>>,
    exit: mpsc::Sender<()>,
) {
    loop {
        let step = {
            let mut queue = lock_unpoison(&core.queue);
            match queue.pop_msg() {
                Some(msg) => Some(msg),
                None if core.stopped.load(Ordering::SeqCst) => break,
                None => {
                    let (mut waited, _) = core
                        .cond
                        .wait_timeout(queue, core.poll_interval)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match waited.pop_msg() {
                        Some(msg) => Some(msg),
                        None if core.stopped.load(Ordering::SeqCst) => break,
                        None => None,
                    }
                }
            }
        };
        match step {
            Some(ActorMsg::Emit(emission)) => {
                let retained = lock_unpoison(&core.queue).on_incoming(emission);
                if !retained {
                    core.flush_ready();
                    core.try_resume();
                }
            }
            Some(ActorMsg::Stop) => break,
            None => core.try_resume(),
        }
    }
    let _ = exit.send(());
}
