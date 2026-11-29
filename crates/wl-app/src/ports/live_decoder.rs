//! Outbound live decoder port — the word-timed LA-2 seam (proposal a6-live
//! §7; plan rust-rewrite-phase17-live, step 17.2).
//!
//! WHY a NEW port: `AsrEnginePort::transcribe_pcm16` is text-only (§6 — "a
//! NEW sibling port"), so this one returns [`WordSpan`]s for the LA-2 scroll
//! math and reuses [`AsrFailure`] — no second error vocabulary. Python's
//! `LocalEngine.process` yields word timings; the driver feeds them straight
//! into `wl_domain::live::La2State`.
//!
//! Absence fails closed (C6): the driver holds `Option<…>` — no adapter, no
//! recording, and NEVER a download (D7: readiness is probed, not fetched).

use wl_domain::dictation::WordSpan;

use crate::ports::AsrFailure;

/// Word-timed decode seam for live LA-2 (Python `LocalEngine` over
/// faster-whisper). `Send + Sync` because the decode thread and the engine
/// share one `Arc`.
pub trait LiveDecoderPort: Send + Sync {
    /// C6 readiness gate + tier hand-off (Python `LocalEngine.start`
    /// L141-167): probe the backend AND locate the resolved `model_id` in
    /// the store — `ModelMissing` → `ModelNotDownloaded`, backend verdicts →
    /// `EngineUnavailable`. Read-only: NEVER downloads or fetches (D7).
    fn start(&self, model_id: &str) -> Result<(), AsrFailure>;

    /// One decode of 16 kHz mono samples → RAW word timings (U6/D2). An
    /// error keeps the tail (the cap bounds it) — Python L223-226 logs and
    /// continues; wl-app has no logger and `AsrFailure` is payload-free.
    fn decode_words(&self, samples_16k_mono: &[i16]) -> Result<Vec<WordSpan>, AsrFailure>;

    /// Measured decode-cost ratios (D12 adaptive cadence); `None` while
    /// unmeasured — honest unknown, never a fabricated number.
    fn estimated_rtf(&self) -> Option<f64>;
}
