//! Shared synchronization state and ordered emission/teardown coordination
//! (`dictation_session.py` parity).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use wl_domain::live::NoticeKind;
use wl_domain::{
    next_seq, next_state, set_segment_status, DegradedNotice, EmissionOut, SegmentRecord,
    SegmentStatus, SessionConfig, SessionState, QUOTA_OFFERING_OPTIONS,
};

use crate::error::InjectionError;
use crate::ports::live_stream::LiveStreamEngine;
use crate::ports::SessionUiPort;
use crate::usecases::quota_gate::{QuotaRefusal, SharedQuotaGate};
use crate::usecases::segment_queue::{lock_unpoison, SessionTyperPort};

const FALLBACK_PASTE_BEEP_HZ: u32 = 1200;
const FALLBACK_PASTE_BEEP_MS: u32 = 200;

pub struct SessionMutable {
    pub state: SessionState,
    pub segments: BTreeMap<i64, SegmentRecord>,
    pub pending: BTreeMap<i64, Vec<EmissionOut>>,
    pub failed: BTreeSet<i64>,
    pub results: Vec<EmissionOut>,
    pub notices: Vec<DegradedNotice>,
    pub expected: i64,
    pub segments_total: i64,
    pub workers_alive: usize,
    pub workers_done: bool,
    pub live_seq: i64,
    pub drain_deadline: Option<Instant>,
    pub drained: bool,
    pub last_dictation: String,
    pub dropped_notice: bool,
}

impl Default for SessionMutable {
    fn default() -> Self {
        Self {
            state: SessionState::Idle,
            segments: BTreeMap::new(),
            pending: BTreeMap::new(),
            failed: BTreeSet::new(),
            results: Vec::new(),
            notices: Vec::new(),
            expected: 0,
            segments_total: 0,
            workers_alive: 0,
            workers_done: true,
            live_seq: 0,
            drain_deadline: None,
            drained: false,
            last_dictation: String::new(),
            dropped_notice: false,
        }
    }
}

pub type FallbackPasteFn = Arc<dyn Fn(&str) -> Result<(), InjectionError> + Send + Sync>;

/// Shared runtime coordination across segmenter, worker(s), emitter, and UI caller.
pub struct SessionShared {
    pub snapshot: Mutex<Option<SessionConfig>>,
    pub engine_id: Mutex<String>,
    pub quota: Mutex<Option<SharedQuotaGate>>,
    pub utc_offset_secs: i32,
    pub drain_timeout: Duration,
    pub aborted: Arc<AtomicBool>,
    pub typer: Mutex<Option<Arc<dyn SessionTyperPort>>>,
    pub live_engine: Mutex<Option<Box<dyn LiveStreamEngine + Send>>>,
    pub ui: Arc<dyn SessionUiPort>,
    pub fallback_paste: Option<FallbackPasteFn>,
    pub mutable: Mutex<SessionMutable>,
    pub cond: Condvar,
}

impl SessionShared {
    pub fn transition(&self, trigger: &str) {
        let mut guard = lock_unpoison(&self.mutable);
        if let Some(next) = next_state(guard.state, trigger) {
            guard.state = next;
            self.cond.notify_all();
        }
    }

    pub fn add_notice(&self, kind: &str, detail: &str, engine_id: &str, reset_hint: &str) {
        let options = if kind == "quota_exhausted" {
            QUOTA_OFFERING_OPTIONS.to_vec()
        } else {
            Vec::new()
        };
        let notice = DegradedNotice {
            kind: kind.to_owned(),
            engine_id: engine_id.to_owned(),
            reset_hint: reset_hint.to_owned(),
            detail: detail.to_owned(),
            options,
        };
        {
            let mut guard = lock_unpoison(&self.mutable);
            guard.notices.push(notice);
        }
        self.ui.set_status(detail, "error");
    }

    pub fn record_quota_refusal(&self, seq: i64, reset_at: i64) {
        let engine_id = lock_unpoison(&self.engine_id).clone();
        let refusal = QuotaRefusal { reset_at };
        let hint = refusal.reset_hint(self.utc_offset_secs);
        let hint_label = if hint.is_empty() {
            "the vendor reset"
        } else {
            &hint
        };
        let detail = format!(
            "Quota exhausted — paused until {hint_label}. \
             Switch engine, finish at stop, or abort (your choice)."
        );
        self.disposition_unit(
            seq,
            "LLMQuotaError",
            Some(("quota_exhausted", &detail, &hint, &engine_id)),
        );
    }

    pub fn disposition_unit(
        &self,
        seq: i64,
        error_kind: &str,
        notice: Option<(&str, &str, &str, &str)>,
    ) {
        {
            let mut guard = lock_unpoison(&self.mutable);
            if let Some(updated) = guard
                .segments
                .get(&seq)
                .and_then(|rec| set_segment_status(rec, SegmentStatus::Failed, Some(error_kind)))
            {
                guard.segments.insert(seq, updated);
            }
        }
        self.publish(seq, Vec::new());
        if let Some((kind, detail, reset_hint, engine_id)) = notice {
            self.add_notice(kind, detail, engine_id, reset_hint);
        }
    }

    pub fn publish(&self, seq: i64, emissions: Vec<EmissionOut>) {
        let mut guard = lock_unpoison(&self.mutable);
        if guard.drained || guard.failed.contains(&seq) || guard.pending.contains_key(&seq) {
            return;
        }
        if emissions.is_empty() {
            guard.failed.insert(seq);
        } else {
            guard.pending.insert(seq, emissions);
        }
        self.cond.notify_all();
    }

    /// Deliver confirmed units in strict `segment_seq` order and assign `emission_seq`.
    pub fn drain_ordered(&self, mut latest: i64) -> i64 {
        let typer = lock_unpoison(&self.typer).clone();
        while !self.aborted.load(Ordering::SeqCst) {
            let batch = {
                let mut guard = lock_unpoison(&self.mutable);
                let expected = guard.expected;
                if guard.failed.remove(&expected) {
                    guard.expected += 1;
                    continue;
                }
                match guard.pending.remove(&expected) {
                    Some(batch) => {
                        guard.expected += 1;
                        batch
                    }
                    None => {
                        if guard.workers_done && expected < guard.segments_total {
                            guard.failed.insert(expected);
                            continue;
                        }
                        return latest;
                    }
                }
            };
            for mut emission in batch {
                latest = next_seq(latest);
                emission.emission_seq = latest;
                {
                    let mut guard = lock_unpoison(&self.mutable);
                    if self.aborted.load(Ordering::SeqCst) {
                        return latest;
                    }
                    guard.results.push(emission.clone());
                }
                if let Some(typer) = &typer {
                    typer.submit(emission);
                }
            }
        }
        latest
    }

    pub fn finish(&self) {
        {
            let mut guard = lock_unpoison(&self.mutable);
            guard.drained = true;
            if let Some(next) = next_state(guard.state, "all_finals_emitted") {
                guard.state = next;
            }
        }
        let text = collect_final_text(self);
        let typer = lock_unpoison(&self.typer).clone();
        let typed_by_actor = if let Some(typer) = &typer {
            typer.stop();
            typer.typed_any()
        } else {
            false
        };
        let paste_err = run_fallback_paste(self, &text, typed_by_actor);
        self.close_live_engine();
        if let Some(err) = paste_err {
            self.ui
                .set_status(&format!("Could not process recording: {err}"), "error");
        } else {
            self.ui
                .set_status("Done. Ready for the next recording.", "ready");
        }
        self.ui.hide_indicator();
        self.ui.set_processing(false);
        self.transition("done");
        self.ui.on_processing_finished();
    }

    pub fn close_live_engine(&self) {
        let live = lock_unpoison(&self.live_engine).take();
        if let Some(mut live) = live {
            live.close();
        }
    }

    pub fn stop_typer(&self) {
        let typer = lock_unpoison(&self.typer).clone();
        if let Some(typer) = typer {
            typer.stop();
        }
    }

    pub fn make_live_emit(shared: &Arc<Self>) -> crate::ports::EmitFn {
        let weak = Arc::clone(shared);
        Arc::new(move |emission| {
            if weak.aborted.load(Ordering::SeqCst) {
                return;
            }
            let seq = {
                let mut guard = lock_unpoison(&weak.mutable);
                let seq = guard.live_seq;
                guard.live_seq += 1;
                guard.segments_total += 1;
                seq
            };
            weak.publish(seq, vec![emission]);
        })
    }

    pub fn live_degraded_sink(shared: &Arc<Self>) -> crate::ports::live_stream::DegradedSink {
        let weak = Arc::clone(shared);
        Arc::new(move |kind: NoticeKind, detail: &str, engine_id: &str| {
            weak.add_notice(kind.as_str(), detail, engine_id, "");
        })
    }
}

fn collect_final_text(shared: &SessionShared) -> String {
    let mut guard = lock_unpoison(&shared.mutable);
    let combined = guard
        .results
        .iter()
        .map(|item| item.text.as_str())
        .filter(|chunk| !chunk.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = combined.trim().to_owned();
    if !trimmed.is_empty() {
        guard.last_dictation = trimmed.clone();
    }
    trimmed
}

fn run_fallback_paste(shared: &SessionShared, text: &str, typed_by_actor: bool) -> Option<String> {
    if text.is_empty() || typed_by_actor || shared.ui.is_exiting() {
        return None;
    }
    let paste_fn = shared.fallback_paste.as_ref()?;
    match paste_fn(text) {
        Ok(()) => {
            shared
                .ui
                .beep(FALLBACK_PASTE_BEEP_HZ, FALLBACK_PASTE_BEEP_MS);
            None
        }
        Err(err) => Some(err.to_string()),
    }
}
