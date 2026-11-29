//! Ordered emission gap-buffer, focus-loss retention state machine, and
//! [`TyperActorDeps`] configuration (`typer_actor.py` parity).
//!
//! WHY separate: isolating the FIFO message queue, `emission_seq` reordering,
//! idempotent duplicate drops, bounded gap skipping, retained backlog, and
//! dependency wiring keeps `typer_actor.rs` concise and well under the module
//! line budget.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use wl_domain::EmissionOut;

use crate::ports::{ClipboardPort, ForegroundPort, InjectorPort, SleeperPort};

use super::focus_guard::FocusGuard;
use super::span_registry::SpanRegistry;

/// Buffered out-of-order submissions allowed while waiting on a missing
/// `emission_seq` before the gap is declared lost (Python `MAX_GAP_SUBMISSIONS`).
pub const MAX_GAP_SUBMISSIONS: usize = 32;
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Outcome vocabulary for one guarded emission attempt (`typer_actor.py`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmissionResult {
    Typed,
    Suppressed,
    FocusChanged,
}

pub type StatusSink = Arc<dyn Fn(&str) + Send + Sync>;
pub type ExitCheck = Arc<dyn Fn() -> bool + Send + Sync>;
pub type ActorClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Injected dependencies and options for [`crate::TyperActor`].
pub struct TyperActorDeps<F: ForegroundPort + Send + Sync + 'static> {
    pub focus_guard: Arc<FocusGuard<F>>,
    pub clipboard: Arc<dyn ClipboardPort + Send + Sync>,
    pub injector: Arc<dyn InjectorPort + Send + Sync>,
    pub sleeper: Arc<dyn SleeperPort + Send + Sync>,
    pub registry: Arc<SpanRegistry>,
    pub insertion_mode: String,
    pub clock: ActorClock,
    pub status: Option<StatusSink>,
    pub is_exiting: Option<ExitCheck>,
    pub max_gap: usize,
    pub poll_interval: Duration,
}

impl<F: ForegroundPort + Send + Sync + 'static> TyperActorDeps<F> {
    /// Construct defaults around the required platform, guard, and span ports.
    pub fn new(
        focus_guard: Arc<FocusGuard<F>>,
        clipboard: Arc<dyn ClipboardPort + Send + Sync>,
        injector: Arc<dyn InjectorPort + Send + Sync>,
        sleeper: Arc<dyn SleeperPort + Send + Sync>,
        registry: Arc<SpanRegistry>,
        clock: ActorClock,
    ) -> Self {
        Self {
            focus_guard,
            clipboard,
            injector,
            sleeper,
            registry,
            insertion_mode: "insert".to_owned(),
            clock,
            status: None,
            is_exiting: None,
            max_gap: MAX_GAP_SUBMISSIONS,
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }

    pub fn with_insertion_mode(mut self, mode: impl Into<String>) -> Self {
        let mode = mode.into();
        if !mode.trim().is_empty() {
            self.insertion_mode = mode;
        }
        self
    }

    pub fn with_status(mut self, sink: StatusSink) -> Self {
        self.status = Some(sink);
        self
    }

    pub fn with_is_exiting(mut self, check: ExitCheck) -> Self {
        self.is_exiting = Some(check);
        self
    }

    pub fn with_max_gap(mut self, max_gap: usize) -> Self {
        self.max_gap = max_gap.max(1);
        self
    }

    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(Duration::from_millis(1));
        self
    }
}

pub(crate) fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) enum ActorMsg {
    Emit(EmissionOut),
    Stop,
}

/// Queue + reordering buffer + focus-pause backlog for [`crate::TyperActor`].
pub(crate) struct OrderBuffer {
    pub(crate) paused: bool,
    msgs: VecDeque<ActorMsg>,
    expected: i64,
    max_gap: usize,
    gap_submissions: usize,
    buffer: BTreeMap<i64, EmissionOut>,
    retained: Vec<EmissionOut>,
    pub(crate) dropped_duplicates: usize,
    pub(crate) dropped_lost: usize,
}

impl OrderBuffer {
    pub(crate) fn new(max_gap: usize) -> Self {
        Self {
            paused: false,
            msgs: VecDeque::new(),
            expected: 0,
            max_gap: max_gap.max(1),
            gap_submissions: 0,
            buffer: BTreeMap::new(),
            retained: Vec::new(),
            dropped_duplicates: 0,
            dropped_lost: 0,
        }
    }

    pub(crate) fn push_emit(&mut self, emission: EmissionOut) {
        self.msgs.push_back(ActorMsg::Emit(emission));
    }

    pub(crate) fn push_stop(&mut self) {
        self.msgs.push_back(ActorMsg::Stop);
    }

    pub(crate) fn pop_msg(&mut self) -> Option<ActorMsg> {
        self.msgs.pop_front()
    }

    /// Route an arriving emission: retain while paused, else insert into gap buffer.
    /// Returns `true` when retained under pause (skip immediate flush).
    pub(crate) fn on_incoming(&mut self, emission: EmissionOut) -> bool {
        if self.paused {
            self.retained.push(emission);
            true
        } else {
            self.hold(emission);
            false
        }
    }

    /// Retain an emission that hit focus loss and transition into paused state.
    pub(crate) fn on_focus_lost(&mut self, emission: EmissionOut) {
        self.retained.push(emission);
        self.paused = true;
    }

    /// Hold an incoming emission: drop stale replays idempotently, buffer
    /// out-of-order emissions, and skip persistent gaps past `max_gap`.
    pub(crate) fn hold(&mut self, emission: EmissionOut) {
        let seq = emission.emission_seq;
        if seq < self.expected {
            self.dropped_duplicates += 1;
            return;
        }
        if self.buffer.contains_key(&seq) {
            return;
        }
        self.buffer.insert(seq, emission);
        if !self.buffer.contains_key(&self.expected) && !self.buffer.is_empty() {
            self.gap_submissions += 1;
            if self.gap_submissions > self.max_gap {
                if let Some(&next_seq) = self.buffer.keys().next() {
                    self.dropped_lost += 1;
                    self.expected = next_seq;
                    self.gap_submissions = 0;
                }
            }
        }
    }

    /// Pop the next in-order emission if not paused and `expected` is buffered.
    pub(crate) fn pop_ready(&mut self) -> Option<EmissionOut> {
        if self.paused {
            return None;
        }
        self.buffer.remove(&self.expected)
    }

    /// Advance expected `emission_seq` after `Typed` (`reset_gap = true`) or
    /// `Suppressed` (`reset_gap = false`), mirroring Python `_flush_ready`.
    pub(crate) fn advance_expected(&mut self, reset_gap: bool) {
        self.expected = self.expected.saturating_add(1);
        if reset_gap {
            self.gap_submissions = 0;
        }
    }

    /// Replay retained items back into the sequence buffer in order without
    /// overwriting newer buffered entries (discarding stale entries already
    /// past `expected`), and clear `paused`.
    pub(crate) fn replay_retained(&mut self) {
        for emission in self.retained.drain(..) {
            if emission.emission_seq < self.expected {
                self.dropped_duplicates += 1;
                continue;
            }
            self.buffer.entry(emission.emission_seq).or_insert(emission);
        }
        self.paused = false;
    }

    /// Total items awaiting delivery across retained backlog, gap buffer, and FIFO queue.
    pub(crate) fn pending_total(&self) -> usize {
        let queued = self
            .msgs
            .iter()
            .filter(|msg| matches!(msg, ActorMsg::Emit(_)))
            .count();
        self.retained.len() + self.buffer.len() + queued
    }

    /// Deterministic oldest-first view of undelivered non-empty phrases across
    /// retained backlog, gap buffer, and any unpopped FIFO messages.
    pub(crate) fn all_retained_texts(&self) -> Vec<String> {
        let queued = self.msgs.iter().filter_map(|msg| match msg {
            ActorMsg::Emit(emission) => Some(emission),
            ActorMsg::Stop => None,
        });
        let mut items: Vec<&EmissionOut> = self
            .retained
            .iter()
            .chain(self.buffer.values())
            .chain(queued)
            .collect();
        items.sort_by_key(|emission| emission.emission_seq);
        items
            .into_iter()
            .filter(|emission| !emission.text.is_empty())
            .map(|emission| emission.text.clone())
            .collect()
    }
}
