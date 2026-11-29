//! Session composition root (`dictation_session.py` parity, D5/D6/D10/M2).
//!
//! Unifies `local`, `chunked`, and `live` recording pipelines behind one
//! immutable [`wl_domain::SessionConfig`], one [`SharedQuotaGate`] (zero silent engine
//! failover), bounded in-memory audio buffers, and ordered [`crate::TyperActor`] output.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wl_domain::config::managed::view_str;
use wl_domain::quota::remaining;
use wl_domain::{
    build_session_config, quota_engine_id, DegradedNotice, EmissionOut, Map, SegmentRecord,
    SessionState, Value,
};

use crate::usecases::block_queue::BlockQueue;
use crate::usecases::polish_engine::{
    polish_last_with_typer, PolishConfig, PolishError, PolishOutcome,
};
use crate::usecases::quota_gate::{QuotaGate, SharedQuotaGate};
use crate::usecases::segment_queue::lock_unpoison;
use crate::usecases::session_error::SessionPreflightError;
use crate::usecases::session_factories::SessionFactories;
use crate::usecases::session_loops::{join_all_threads, join_threads_bounded};
use crate::usecases::session_preflight::{
    least_privilege_keys, preflight_session, DICTATION_MODES,
};
use crate::usecases::session_runtime::{SessionMutable, SessionShared};

pub type QuotaWindowSnapshot = (String, i64, i64, i64);
pub type QuotaSnapshot = Vec<(String, Vec<QuotaWindowSnapshot>)>;

/// Session orchestrator owning queues, worker threads, quota ledger, and typed delivery.
pub struct DictationSession {
    factories: SessionFactories,
    shared: Arc<SessionShared>,
    block_q: Option<Arc<BlockQueue>>,
    threads: Vec<JoinHandle<()>>,
    session_counter: u64,
}

impl DictationSession {
    pub fn new(factories: SessionFactories) -> Self {
        let ui = Arc::clone(&factories.ui);
        let fallback_paste = factories.fallback_paste.clone();
        let drain_timeout = factories.drain_timeout;
        let utc_offset_secs = factories.utc_offset_secs;
        Self {
            factories,
            shared: Arc::new(SessionShared {
                snapshot: Mutex::new(None),
                engine_id: Mutex::new("local".to_owned()),
                quota: Mutex::new(None),
                utc_offset_secs,
                drain_timeout,
                aborted: Arc::new(AtomicBool::new(false)),
                typer: Mutex::new(None),
                live_engine: Mutex::new(None),
                ui,
                fallback_paste,
                mutable: Mutex::new(SessionMutable::default()),
                cond: Condvar::new(),
            }),
            block_q: None,
            threads: Vec::new(),
            session_counter: 0,
        }
    }

    pub fn state(&self) -> SessionState {
        lock_unpoison(&self.shared.mutable).state
    }

    pub fn is_active(&self) -> bool {
        self.state() != SessionState::Idle
    }

    pub fn emissions(&self) -> Vec<EmissionOut> {
        lock_unpoison(&self.shared.mutable).results.clone()
    }

    pub fn notices(&self) -> Vec<DegradedNotice> {
        lock_unpoison(&self.shared.mutable).notices.clone()
    }

    pub fn segments(&self) -> Vec<SegmentRecord> {
        lock_unpoison(&self.shared.mutable)
            .segments
            .values()
            .cloned()
            .collect()
    }

    pub fn dropped_blocks(&self) -> usize {
        self.block_q.as_ref().map_or(0, |q| q.dropped_blocks())
    }

    /// Read-only quota countdown snapshot: `(engine_id, [(window_id, used, limit, reset_at)])`.
    pub fn quota_snapshot(&self) -> QuotaSnapshot {
        let gate = lock_unpoison(&self.shared.quota).clone();
        let Some(gate) = gate else {
            return Vec::new();
        };
        let guard = lock_unpoison(&gate);
        guard
            .snapshot()
            .engines
            .iter()
            .map(|(id, row)| {
                let win = row
                    .windows
                    .iter()
                    .map(|w| (w.window_id.clone(), w.used, w.limit, w.reset_at))
                    .collect();
                (id.clone(), win)
            })
            .collect()
    }

    /// Remaining budget (`-1` when unknown/unlimited).
    pub fn quota_remaining(&self, engine_id: &str) -> i64 {
        let gate = lock_unpoison(&self.shared.quota).clone();
        let Some(gate) = gate else {
            return -1;
        };
        let now = (self.factories.clock)();
        let guard = lock_unpoison(&gate);
        remaining(guard.snapshot(), engine_id, now)
    }

    /// Preflight fail-closed checks BEFORE audio capture.
    pub fn preflight(
        &self,
        view: &Map<String, Value>,
        all_keys: &BTreeMap<String, String>,
    ) -> Result<String, SessionPreflightError> {
        let has_local_backend = self
            .factories
            .asr
            .as_ref()
            .is_some_and(|asr| asr.probe_backend().is_ok())
            || self.factories.live_decoder.is_some()
            || self.factories.segment_engine_factory.is_some();
        let has_ws = self.factories.live_transport.is_some();
        preflight_session(
            view,
            all_keys,
            has_local_backend,
            has_ws,
            self.factories.gateway.as_ref(),
        )
    }

    /// Mode router for starting a session; `false` delegates to classic mode.
    pub fn maybe_start(
        &mut self,
        view: &Map<String, Value>,
        all_keys: &BTreeMap<String, String>,
    ) -> bool {
        let mode = view_str(view, "dictation_mode", "");
        if !DICTATION_MODES.contains(&mode) {
            return false;
        }
        if self.is_active() {
            return true;
        }
        let resolved = match self.preflight(view, all_keys) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.fail_start(&err.to_string(), false);
                return true;
            }
        };
        self.session_counter = self.session_counter.saturating_add(1);
        let session_id = format!("sess-{:016x}", self.session_counter);
        let started_epoch = (self.factories.clock)();
        let scoped_keys = least_privilege_keys(view, all_keys, mode, &resolved);
        let snapshot = build_session_config(view, session_id, started_epoch, scoped_keys);
        let engine_id = match mode {
            "local" => "local".to_owned(),
            "live" => snapshot.live_engine.clone(),
            _ => quota_engine_id(&snapshot.chunked_engine, &snapshot.provider_id),
        };
        let quota: SharedQuotaGate = Arc::new(Mutex::new(QuotaGate::for_session(
            engine_id.clone(),
            &snapshot.quota_limits,
            Arc::clone(&self.factories.clock),
        )));
        join_all_threads(&mut self.threads);
        match self.factories.start_pipeline(
            &self.shared,
            &mut self.threads,
            mode,
            &resolved,
            snapshot,
            engine_id,
            quota,
        ) {
            Ok(block_q) => self.block_q = Some(block_q),
            Err(err) => {
                self.fail_start(&err.to_string(), true);
                return true;
            }
        }
        self.factories.ui.beep(1000, 100);
        self.factories.ui.set_status(
            "Recording in progress. Press the shortcut to stop.",
            "recording",
        );
        self.factories
            .ui
            .show_indicator("Recording", "Listening for your voice", "recording");
        true
    }

    fn fail_start(&self, message: &str, reset_processing: bool) {
        self.factories.ui.set_status(message, "error");
        self.factories.ui.beep(400, 300);
        if reset_processing {
            self.factories.ui.set_processing(false);
            self.factories.ui.on_processing_finished();
        }
    }

    pub fn request_stop(&mut self) {
        if self.state() != SessionState::Recording {
            return;
        }
        self.shared.transition("stop_requested");
        {
            let mut guard = lock_unpoison(&self.shared.mutable);
            guard.drain_deadline = Some(Instant::now() + self.shared.drain_timeout);
        }
        self.factories.ui.beep(800, 100);
        self.factories
            .ui
            .set_status("Processing your recording...", "processing");
        self.factories
            .ui
            .show_indicator("Processing", "Turning speech into text", "processing");
        if let Err(err) = self.factories.capture.stop_block_stream() {
            let engine_id = lock_unpoison(&self.shared.engine_id).clone();
            self.shared
                .add_notice("unit_error", &err.to_string(), &engine_id, "");
        }
        if let Some(block_q) = self.block_q.take() {
            block_q.close();
        }
    }

    /// M2 extended: abort from ANY state, freeze actor injection, join threads boundedly, clean up.
    pub fn abort_all(&mut self, _reason: &str) {
        if self.state() == SessionState::Idle {
            return;
        }
        self.shared.aborted.store(true, Ordering::SeqCst);
        let typer = lock_unpoison(&self.shared.typer).clone();
        if let Some(typer) = typer {
            typer.abort();
        }
        self.shared.cond.notify_all();
        self.shared.transition("abort");
        let _ = self.factories.capture.stop_block_stream();
        if let Some(block_q) = self.block_q.take() {
            block_q.close();
        }
        join_threads_bounded(&mut self.threads, self.factories.join_timeout);
        {
            let mut guard = lock_unpoison(&self.shared.mutable);
            guard.results.clear();
            guard.pending.clear();
            guard.failed.clear();
        }
        self.shared.close_live_engine();
        self.shared.stop_typer();
        self.shared.transition("abort_done");
        self.factories.ui.hide_indicator();
        self.factories.ui.set_processing(false);
        self.factories.ui.on_processing_finished();
    }

    pub fn wait_until_idle(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = lock_unpoison(&self.shared.mutable);
        while guard.state != SessionState::Idle {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            guard = match self.shared.cond.wait_timeout(guard, deadline - now) {
                Ok(pair) => pair.0,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        drop(guard);
        join_all_threads(&mut self.threads);
        true
    }

    pub fn resume_focus(&self) {
        let typer = lock_unpoison(&self.shared.typer).clone();
        if let Some(typer) = typer {
            typer.reset_focus_target();
        }
    }

    /// U.4 tray/button entry: re-clean last memory-only dictation over the session's surviving typer.
    pub fn polish_last_dictation(
        &self,
        view: &Map<String, Value>,
        all_keys: &BTreeMap<String, String>,
        on_windows: bool,
    ) -> Option<Result<PolishOutcome, PolishError>> {
        if self.is_active() {
            return None;
        }
        let last = lock_unpoison(&self.shared.mutable).last_dictation.clone();
        let typer = lock_unpoison(&self.shared.typer).clone()?;
        if last.is_empty() {
            return None;
        }
        let dummy = build_session_config(view, "polish", 0, all_keys.clone());
        let cfg = PolishConfig::from_session(&dummy);
        let now = (self.factories.clock)();
        Some(polish_last_with_typer(
            &last,
            typer.as_ref(),
            self.factories.gateway.as_ref(),
            &cfg,
            now,
            on_windows,
        ))
    }
}

impl Drop for DictationSession {
    fn drop(&mut self) {
        if self.is_active() {
            self.abort_all("drop");
        } else {
            join_all_threads(&mut self.threads);
        }
    }
}
