//! Outbound ports for live audio capture, VAD scoring, and session UI notices
//! (`audio_recorder.py`, `vad_segmenter.py`, `dictation_session.py` app seam).
//!
//! Pure port traits + user-safe error vocabulary (`D11`: zero OS details, zero
//! paths, zero audio bytes).

use std::fmt;
use std::sync::Arc;

use thiserror::Error;

/// Non-blocking PCM16 mono block sink invoked by capture drivers (`BlockQueue::offer`).
pub type AudioBlockSink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

/// Recording failures mapped 1:1 from Python `audio_recorder.RecorderError` copy.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum RecorderError {
    #[error("Another recording is already active.")]
    AlreadyActive,
    #[error("The previous recording is still shutting down. Please try again.")]
    BusyStopping,
    #[error("Block stream requires a valid audio sink.")]
    InvalidSink,
    #[error("Recording failed. Please try again.")]
    StreamFailed,
    #[error("The recording did not stop cleanly. Please try again.")]
    StopTimeout,
    #[error("Recording could not start. Check your microphone and try again.")]
    StartFailed,
}

/// Outbound D10 in-memory capture port (no disk temp WAV files).
pub trait AudioCapturePort: Send + Sync {
    /// Start streaming 16 kHz mono s16le blocks into `on_block` (callback must not block).
    fn start_block_stream(&self, on_block: AudioBlockSink) -> Result<(), RecorderError>;
    /// Stop streaming with bounded join; surfaces async stream errors.
    fn stop_block_stream(&self) -> Result<(), RecorderError>;
}

/// Outbound Silero/VAD window probability scorer over normalized 512-sample chunks.
pub trait VadScorerPort: Send {
    fn score_window(&mut self, samples_512: &[f32]) -> f32;
}

/// UI callback sink invoked by [`crate::usecases::DictationSession`]
/// (`self._app` duck-typed seam in `dictation_session.py`, dependency arrow UI -> App).
pub trait SessionUiPort: Send + Sync {
    fn set_status(&self, message: &str, state: &str);
    fn show_indicator(&self, title: &str, detail: &str, state: &str);
    fn hide_indicator(&self);
    fn beep(&self, freq_hz: u32, duration_ms: u32);
    fn is_exiting(&self) -> bool;
    fn set_processing(&self, active: bool);
    fn on_processing_finished(&self);
}

/// Default no-op UI adapter for headless tests.
pub struct NullSessionUi;

impl fmt::Debug for NullSessionUi {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("NullSessionUi")
    }
}

impl SessionUiPort for NullSessionUi {
    fn set_status(&self, _message: &str, _state: &str) {}
    fn show_indicator(&self, _title: &str, _detail: &str, _state: &str) {}
    fn hide_indicator(&self) {}
    fn beep(&self, _freq_hz: u32, _duration_ms: u32) {}
    fn is_exiting(&self) -> bool {
        false
    }
    fn set_processing(&self, _active: bool) {}
    fn on_processing_finished(&self) {}
}
