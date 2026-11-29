//! Segmenter, live feed, and ordered emitter worker loops (`dictation_session.py` parity).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};

use wl_domain::{
    set_segment_status, PcmRing, RawSpan, SegmentIn, SegmentRecord, SegmentStatus, SessionConfig,
    VadConfig, VadSegmenter, PCM_SAMPLE_RATE_HZ,
};

use crate::ports::live_stream::LiveStreamEngine;
use crate::ports::VadScorerPort;
use crate::usecases::block_queue::{BlockQueue, BlockTake};
use crate::usecases::segment_queue::{
    lock_unpoison, SegmentQueue, SEGMENT_POLL_TIMEOUT, SEGMENT_QUEUE_MAX,
};
use crate::usecases::session_runtime::SessionShared;
use crate::usecases::session_worker::{worker_loop, WorkerRunner};

const BYTES_PER_SECOND: usize = (PCM_SAMPLE_RATE_HZ as usize) * 2;
const MAX_MERGE_BYTES: usize = 30 * BYTES_PER_SECOND;
const PUT_TIMEOUT: Duration = Duration::from_secs(5);
const BLOCK_POLL_TIMEOUT: Duration = Duration::from_millis(250);

pub fn segmenter_loop(
    shared: Arc<SessionShared>,
    block_q: Arc<BlockQueue>,
    segment_q: Arc<SegmentQueue>,
    mut vad: VadSegmenter,
    mut scorer: Box<dyn VadScorerPort>,
    session_id: String,
    ring_cap_bytes: usize,
) {
    let mut ring = PcmRing::new(ring_cap_bytes);
    let mut seq = 0i64;
    let mut candidate: Option<RawSpan> = None;

    while !shared.aborted.load(Ordering::SeqCst) {
        match block_q.take(BLOCK_POLL_TIMEOUT) {
            BlockTake::EndOfStream => break,
            BlockTake::Timeout => continue,
            BlockTake::Block(bytes) => {
                ring.append(&bytes);
                if ring.overflowed() {
                    emit_overflow_once(&shared);
                }
                let spans = vad.feed(&bytes, &mut |window| scorer.score_window(window));
                for span in spans {
                    seq = offer_span(
                        &shared,
                        &segment_q,
                        &ring,
                        &session_id,
                        &mut candidate,
                        seq,
                        span,
                        false,
                    );
                }
            }
        }
    }

    if !shared.aborted.load(Ordering::SeqCst) {
        if let Some(final_span) = vad.flush() {
            seq = offer_span(
                &shared,
                &segment_q,
                &ring,
                &session_id,
                &mut candidate,
                seq,
                final_span,
                true,
            );
        } else if candidate.is_some() {
            let _ = flush_candidate(&shared, &segment_q, &ring, &session_id, &mut candidate, seq);
        }
    }
    let _ = seq;
    segment_q.mark_eos();
}

fn emit_overflow_once(shared: &SessionShared) {
    let should_notice = {
        let mut guard = lock_unpoison(&shared.mutable);
        if guard.dropped_notice {
            false
        } else {
            guard.dropped_notice = true;
            true
        }
    };
    if should_notice {
        let engine_id = lock_unpoison(&shared.engine_id).clone();
        shared.add_notice(
            "queue_overflow",
            "Running reduced: audio was dropped under load.",
            &engine_id,
            "",
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn offer_span(
    shared: &SessionShared,
    segment_q: &SegmentQueue,
    ring: &PcmRing,
    session_id: &str,
    candidate: &mut Option<RawSpan>,
    seq: i64,
    span: RawSpan,
    force: bool,
) -> i64 {
    let merged = match *candidate {
        None => span,
        Some(prev) => RawSpan {
            start_byte: prev.start_byte,
            end_byte: span.end_byte,
        },
    };
    *candidate = Some(merged);
    if !force
        && segment_q.len() >= SEGMENT_QUEUE_MAX - 1
        && merged.end_byte.saturating_sub(merged.start_byte) < MAX_MERGE_BYTES
    {
        return seq;
    }
    flush_candidate(shared, segment_q, ring, session_id, candidate, seq)
}

fn flush_candidate(
    shared: &SessionShared,
    segment_q: &SegmentQueue,
    ring: &PcmRing,
    session_id: &str,
    candidate: &mut Option<RawSpan>,
    seq: i64,
) -> i64 {
    let Some(span) = candidate.take() else {
        return seq;
    };
    let pcm16 = ring.read_range(span.start_byte, span.end_byte);
    if pcm16.is_empty() {
        return seq;
    }
    let bps = BYTES_PER_SECOND as f64;
    let segment_in = SegmentIn {
        segment_seq: seq,
        audio_seconds: pcm16.len() as f64 / bps,
        pcm16,
        speech_start_s: span.start_byte as f64 / bps,
        speech_end_s: span.end_byte as f64 / bps,
    };
    let record = SegmentRecord::queued(
        session_id,
        seq,
        span.start_byte,
        span.end_byte,
        BYTES_PER_SECOND,
    );
    {
        let mut guard = lock_unpoison(&shared.mutable);
        guard.segments.insert(seq, record.clone());
        guard.segments_total += 1;
    }
    if segment_q.push_timeout(segment_in, PUT_TIMEOUT, &shared.aborted) {
        seq + 1
    } else {
        {
            let mut guard = lock_unpoison(&shared.mutable);
            if let Some(updated) = set_segment_status(&record, SegmentStatus::Dropped, None) {
                guard.segments.insert(seq, updated);
            }
        }
        shared.publish(seq, Vec::new());
        let engine_id = lock_unpoison(&shared.engine_id).clone();
        shared.add_notice(
            "queue_overflow",
            "A speech segment could not be queued and was discarded.",
            &engine_id,
            "",
        );
        seq + 1
    }
}

pub fn live_feed_loop(
    shared: Arc<SessionShared>,
    block_q: Arc<BlockQueue>,
    mut engine: Box<dyn LiveStreamEngine + Send>,
    mut vad: VadSegmenter,
    mut scorer: Box<dyn VadScorerPort>,
) {
    while !shared.aborted.load(Ordering::SeqCst) {
        match block_q.take(BLOCK_POLL_TIMEOUT) {
            BlockTake::EndOfStream => break,
            BlockTake::Timeout => continue,
            BlockTake::Block(bytes) => {
                engine.push_audio(&bytes);
                let spans = vad.feed(&bytes, &mut |window| scorer.score_window(window));
                if !spans.is_empty() {
                    engine.flush();
                }
            }
        }
    }
    if !shared.aborted.load(Ordering::SeqCst) {
        engine.flush();
    }
    *lock_unpoison(&shared.live_engine) = Some(engine);
    let mut guard = lock_unpoison(&shared.mutable);
    guard.workers_done = true;
    shared.cond.notify_all();
}

pub fn emitter_loop(shared: Arc<SessionShared>) {
    let mut latest = -1i64;
    while !shared.aborted.load(Ordering::SeqCst) {
        latest = shared.drain_ordered(latest);
        let mut guard = lock_unpoison(&shared.mutable);
        if shared.aborted.load(Ordering::SeqCst) {
            break;
        }
        if guard.workers_done && guard.expected >= guard.segments_total {
            break;
        }
        if let Some(deadline) = guard.drain_deadline {
            if Instant::now() >= deadline {
                drop(guard);
                let engine_id = lock_unpoison(&shared.engine_id).clone();
                shared.add_notice(
                    "unit_error",
                    "Some audio could not be processed in time; the rest was completed.",
                    &engine_id,
                    "",
                );
                break;
            }
        }
        guard = match shared.cond.wait_timeout(guard, SEGMENT_POLL_TIMEOUT) {
            Ok(pair) => pair.0,
            Err(poisoned) => poisoned.into_inner().0,
        };
        drop(guard);
    }
    if !shared.aborted.load(Ordering::SeqCst) {
        shared.finish();
    }
}

pub fn spawn_live_threads(
    threads: &mut Vec<JoinHandle<()>>,
    shared: &Arc<SessionShared>,
    live: Box<dyn LiveStreamEngine + Send>,
    vad_cfg: VadConfig,
    block_q: Arc<BlockQueue>,
    scorer: Box<dyn VadScorerPort>,
) {
    let vad = VadSegmenter::new(vad_cfg);
    let feed_shared = Arc::clone(shared);
    if let Ok(h) = Builder::new()
        .name("dictation-live-feed".to_owned())
        .spawn(move || live_feed_loop(feed_shared, block_q, live, vad, scorer))
    {
        threads.push(h);
    }
    spawn_emitter(threads, shared);
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_segment_threads(
    threads: &mut Vec<JoinHandle<()>>,
    shared: &Arc<SessionShared>,
    runners: Vec<WorkerRunner>,
    snapshot: &SessionConfig,
    vad_cfg: VadConfig,
    block_q: Arc<BlockQueue>,
    scorer: Box<dyn VadScorerPort>,
    ring_cap: usize,
) {
    {
        let mut guard = lock_unpoison(&shared.mutable);
        guard.workers_alive = runners.len();
        guard.workers_done = false;
    }
    let segment_q = Arc::new(SegmentQueue::new(SEGMENT_QUEUE_MAX));
    let vad = VadSegmenter::new(vad_cfg);
    let seg_shared = Arc::clone(shared);
    let seg_sq = Arc::clone(&segment_q);
    let sid = snapshot.session_id.clone();
    if let Ok(h) = Builder::new()
        .name("dictation-segmenter".to_owned())
        .spawn(move || segmenter_loop(seg_shared, block_q, seg_sq, vad, scorer, sid, ring_cap))
    {
        threads.push(h);
    }
    for (idx, runner) in runners.into_iter().enumerate() {
        let w_shared = Arc::clone(shared);
        let w_sq = Arc::clone(&segment_q);
        if let Ok(h) = Builder::new()
            .name(format!("dictation-worker-{idx}"))
            .spawn(move || worker_loop(w_shared, w_sq, runner))
        {
            threads.push(h);
        }
    }
    spawn_emitter(threads, shared);
}

fn spawn_emitter(threads: &mut Vec<JoinHandle<()>>, shared: &Arc<SessionShared>) {
    let emit_shared = Arc::clone(shared);
    if let Ok(h) = Builder::new()
        .name("dictation-emitter".to_owned())
        .spawn(move || emitter_loop(emit_shared))
    {
        threads.push(h);
    }
}

pub fn join_threads_bounded(threads: &mut Vec<JoinHandle<()>>, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    for handle in threads.drain(..) {
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
}

pub fn join_all_threads(threads: &mut Vec<JoinHandle<()>>) {
    for handle in threads.drain(..) {
        let _ = handle.join();
    }
}
