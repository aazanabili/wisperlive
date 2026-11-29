//! Bounded segment queue, mutex guard helper, and object-safe typer adapter trait.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use wl_domain::{EmissionOut, SegmentIn};

use crate::error::InjectionError;
use crate::injection::span_registry::SpanRegistry;
use crate::injection::typer_actor::TyperActor;
use crate::ports::ForegroundPort;

pub const SEGMENT_QUEUE_MAX: usize = 3;
pub const SEGMENT_POLL_TIMEOUT: Duration = Duration::from_millis(200);

/// Poisoning-resilient mutex lock helper (`wl-app` total-fn discipline).
pub fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Object-safe typer facade decoupling [`super::DictationSession`] from generic `ForegroundPort`.
pub trait SessionTyperPort: Send + Sync {
    fn start(&self);
    fn submit(&self, emission: EmissionOut) -> bool;
    fn abort(&self);
    fn stop(&self);
    fn typed_any(&self) -> bool;
    fn reset_focus_target(&self);
    fn registry(&self) -> &Arc<SpanRegistry>;
    fn focus_unchanged(&self) -> bool;
    fn tap_back(&self, count: i32) -> Result<(), InjectionError>;
    fn type_text(&self, text: &str) -> Result<(), InjectionError>;
    fn paste_clipboard(&self, text: &str) -> Result<(), InjectionError>;
}

impl<F: ForegroundPort + Send + Sync + 'static> SessionTyperPort for TyperActor<F> {
    fn start(&self) {
        TyperActor::start(self);
    }

    fn submit(&self, emission: EmissionOut) -> bool {
        TyperActor::submit(self, emission)
    }

    fn abort(&self) {
        TyperActor::abort(self);
    }

    fn stop(&self) {
        TyperActor::stop(self);
    }

    fn typed_any(&self) -> bool {
        TyperActor::typed_any(self)
    }

    fn reset_focus_target(&self) {
        self.focus_guard().reset_target();
    }

    fn registry(&self) -> &Arc<SpanRegistry> {
        TyperActor::registry(self)
    }

    fn focus_unchanged(&self) -> bool {
        self.focus_guard().unchanged()
    }

    fn tap_back(&self, count: i32) -> Result<(), InjectionError> {
        TyperActor::tap_back(self, count)
    }

    fn type_text(&self, text: &str) -> Result<(), InjectionError> {
        TyperActor::type_text(self, text)
    }

    fn paste_clipboard(&self, text: &str) -> Result<(), InjectionError> {
        TyperActor::paste_clipboard(self, text)
    }
}

pub enum SegmentTake {
    Item(SegmentIn),
    Timeout,
    EndOfStream,
}

/// Bounded queue holding merged speech units (`SEGMENT_QUEUE_MAX = 3`) between
/// segmenter and worker threads.
pub struct SegmentQueue {
    cap: usize,
    inner: Mutex<(VecDeque<SegmentIn>, bool)>,
    cond: Condvar,
}

impl SegmentQueue {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            inner: Mutex::new((VecDeque::new(), false)),
            cond: Condvar::new(),
        }
    }

    pub fn len(&self) -> usize {
        lock_unpoison(&self.inner).0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn push_timeout(&self, item: SegmentIn, timeout: Duration, aborted: &AtomicBool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = lock_unpoison(&self.inner);
        while guard.0.len() >= self.cap {
            if guard.1 || aborted.load(Ordering::SeqCst) {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            guard = match self.cond.wait_timeout(guard, deadline - now) {
                Ok(pair) => pair.0,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        if guard.1 || aborted.load(Ordering::SeqCst) {
            return false;
        }
        guard.0.push_back(item);
        self.cond.notify_all();
        true
    }

    pub fn pop_timeout(&self, timeout: Duration, aborted: &AtomicBool) -> SegmentTake {
        let deadline = Instant::now() + timeout;
        let mut guard = lock_unpoison(&self.inner);
        loop {
            if aborted.load(Ordering::SeqCst) {
                return SegmentTake::EndOfStream;
            }
            if let Some(item) = guard.0.pop_front() {
                self.cond.notify_all();
                return SegmentTake::Item(item);
            }
            if guard.1 {
                return SegmentTake::EndOfStream;
            }
            let now = Instant::now();
            if now >= deadline {
                return SegmentTake::Timeout;
            }
            guard = match self.cond.wait_timeout(guard, deadline - now) {
                Ok(pair) => pair.0,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    pub fn mark_eos(&self) {
        let mut guard = lock_unpoison(&self.inner);
        guard.1 = true;
        self.cond.notify_all();
    }
}
