//! Segment worker loop driving real [`ChunkedEngine`]/[`LocalEngine`] or
//! injected custom [`SessionSegmentEngine`] mocks (`_worker_loop` parity).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use wl_domain::{set_segment_status, EmissionOut, ModelManifest, SegmentIn, SegmentStatus};

use crate::ports::{AsrEnginePort, ProviderGatewayPort, VerifiedModelStorePort};
use crate::usecases::chunked_engine::{ChunkedEngine, ChunkedEngineConfig};
use crate::usecases::local_engine::{LocalEngine, LocalEngineConfig};
use crate::usecases::quota_gate::{reserve_shared, SharedQuotaGate};
use crate::usecases::segment_queue::{
    lock_unpoison, SegmentQueue, SegmentTake, SEGMENT_POLL_TIMEOUT,
};
use crate::usecases::session_error::{
    ArcAsr, ArcGateway, SessionEngineError, SessionSegmentEngine,
};
use crate::usecases::session_runtime::SessionShared;

/// Execution strategy executed inside each segment worker thread.
pub enum WorkerRunner {
    Chunked {
        gateway: Arc<dyn ProviderGatewayPort + Send + Sync>,
        config: ChunkedEngineConfig,
        quota: SharedQuotaGate,
    },
    Local {
        asr: Arc<dyn AsrEnginePort + Send + Sync>,
        gateway: Arc<dyn ProviderGatewayPort + Send + Sync>,
        config: LocalEngineConfig,
        quota: SharedQuotaGate,
        /// HN-RS23-07 (Design A): non-optional — a local worker can only be
        /// constructed with verified-store wiring, so skipping verification
        /// cannot compile (no `LocalEngine::new` fallback in `worker_loop`).
        verified_store: (Arc<dyn VerifiedModelStorePort>, ModelManifest),
    },
    Custom {
        engine: Box<dyn SessionSegmentEngine>,
        quota: SharedQuotaGate,
    },
}

pub fn worker_loop(shared: Arc<SessionShared>, segment_q: Arc<SegmentQueue>, runner: WorkerRunner) {
    match runner {
        WorkerRunner::Chunked {
            gateway,
            config,
            quota,
        } => {
            let gw = ArcGateway(gateway);
            let mut engine = ChunkedEngine::new(&gw, quota);
            if let Err(err) = engine.start(config) {
                let mapped = SessionEngineError::from_chunked(err);
                drain_failed_start(&shared, &segment_q, &mapped);
                finish_worker(&shared);
                return;
            }
            drive_segments(&shared, &segment_q, |seg| {
                engine
                    .process(seg)
                    .map_err(SessionEngineError::from_chunked)
            });
            engine.close();
        }
        WorkerRunner::Local {
            asr,
            gateway,
            config,
            quota,
            verified_store,
        } => {
            let asr_wrap = ArcAsr(asr);
            let gw = ArcGateway(gateway);
            let (store, manifest) = verified_store;
            let mut engine = LocalEngine::with_verified_store(
                &asr_wrap,
                &gw,
                quota,
                store.as_ref(),
                manifest.clone(),
            );
            if let Err(err) = engine.start(config) {
                let mapped = SessionEngineError::from_local(err);
                drain_failed_start(&shared, &segment_q, &mapped);
                finish_worker(&shared);
                return;
            }
            drive_segments(&shared, &segment_q, |seg| {
                engine.process(seg).map_err(SessionEngineError::from_local)
            });
            engine.close();
        }
        WorkerRunner::Custom { mut engine, quota } => {
            drive_segments(&shared, &segment_q, |seg| {
                if let Err(refusal) = reserve_shared(&quota, seg.audio_seconds) {
                    return Err(SessionEngineError::QuotaExhausted {
                        reset_at: refusal.reset_at,
                    });
                }
                engine.process(seg)
            });
            engine.close();
        }
    }
    finish_worker(&shared);
}

fn finish_worker(shared: &SessionShared) {
    let mut guard = lock_unpoison(&shared.mutable);
    guard.workers_alive = guard.workers_alive.saturating_sub(1);
    if guard.workers_alive == 0 {
        guard.workers_done = true;
        shared.cond.notify_all();
    }
}

fn drain_failed_start(shared: &SessionShared, segment_q: &SegmentQueue, err: &SessionEngineError) {
    while !shared.aborted.load(Ordering::SeqCst) {
        match segment_q.pop_timeout(SEGMENT_POLL_TIMEOUT, &shared.aborted) {
            SegmentTake::EndOfStream => break,
            SegmentTake::Timeout => continue,
            SegmentTake::Item(seg) => handle_engine_err(shared, seg.segment_seq, err),
        }
    }
}

fn drive_segments<F>(shared: &SessionShared, segment_q: &SegmentQueue, mut process: F)
where
    F: FnMut(&SegmentIn) -> Result<Vec<EmissionOut>, SessionEngineError>,
{
    while !shared.aborted.load(Ordering::SeqCst) {
        let seg = match segment_q.pop_timeout(SEGMENT_POLL_TIMEOUT, &shared.aborted) {
            SegmentTake::EndOfStream => break,
            SegmentTake::Timeout => continue,
            SegmentTake::Item(seg) => seg,
        };
        let seq = seg.segment_seq;
        {
            let mut guard = lock_unpoison(&shared.mutable);
            if let Some(updated) = guard
                .segments
                .get(&seq)
                .and_then(|rec| set_segment_status(rec, SegmentStatus::Transcribing, None))
            {
                guard.segments.insert(seq, updated);
            }
        }
        match process(&seg) {
            Ok(emissions) => {
                {
                    let mut guard = lock_unpoison(&shared.mutable);
                    if let Some(updated) = guard
                        .segments
                        .get(&seq)
                        .and_then(|rec| set_segment_status(rec, SegmentStatus::Confirmed, None))
                    {
                        guard.segments.insert(seq, updated);
                    }
                }
                shared.publish(seq, emissions);
            }
            Err(err) => handle_engine_err(shared, seq, &err),
        }
    }
}

fn handle_engine_err(shared: &SessionShared, seq: i64, err: &SessionEngineError) {
    match err {
        SessionEngineError::QuotaExhausted { reset_at } => {
            shared.record_quota_refusal(seq, *reset_at);
        }
        SessionEngineError::Config(kind) => shared.disposition_unit(seq, kind, None),
        SessionEngineError::UnitError { kind, detail } => {
            let engine_id = lock_unpoison(&shared.engine_id).clone();
            shared.disposition_unit(seq, kind, Some(("unit_error", detail, "", &engine_id)));
        }
        SessionEngineError::Fatal(kind) => {
            let engine_id = lock_unpoison(&shared.engine_id).clone();
            shared.disposition_unit(
                seq,
                kind,
                Some((
                    "unit_error",
                    "Part of the recording could not be processed.",
                    "",
                    &engine_id,
                )),
            );
        }
    }
}
