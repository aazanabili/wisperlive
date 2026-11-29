//! ASR & Silero-VAD ONNX seam (Phase 6 & Phase 23) — typed boundaries to
//! whisper.cpp and Silero VAD (`silero_vad.onnx`), features OFF by default.
//!
//! * Both `whisper` and `silero-vad` features are OFF by default. Without them
//!   both [`transcribe_pcm16`] and [`SileroVadScorer`] fail closed with
//!   `BackendUnavailable`, so the workspace builds cleanly without cmake or ORT.
//! * With the feature (CPU only): the model must already exist on disk as a
//!   loadable GGML whisper model. An empty, missing, or non-GGML path is
//!   [`AsrError::ModelMissing`]. Nothing is ever downloaded and neither audio
//!   nor transcript text is ever logged (plan `## Bindings`).
//! * [`WhisperCppAsr`] (proposal a6-local §1, step 14.4) is the ADDITIVE
//!   adapter that implements `wl_app::ports::AsrEnginePort` by delegating to
//!   the pinned free function below — feature OFF, both entry points fail
//!   closed with `AsrFailure::BackendUnavailable` (D8: LOCAL is hidden WITH
//!   a reason). Nothing here enables the feature and the seam signature is
//!   NOT widened.

pub mod cached;
#[cfg(feature = "whisper")]
mod live_words;
#[cfg(feature = "silero-vad")]
mod silero_backend;
pub mod vad;
#[cfg(feature = "whisper")]
mod whisper_backend;

use std::path::Path;

pub use cached::{CachedWhisperAsr, WhisperCppLiveDecoder};
pub use vad::{SileroVadScorer, VadError};

use wl_app::ports::{AsrEnginePort, AsrFailure};

use thiserror::Error;

/// Whisper's fixed capture contract: 16 kHz, mono, 16-bit PCM. The whisper
/// mel frontend accepts exactly this rate — there is no runtime resampler.
pub const SAMPLE_RATE_HZ: u32 = 16_000;

/// Typed ASR failures. `Display` strings are redacted by construction: no
/// file paths, no OS messages, no audio, no transcript text (plan bindings).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AsrError {
    #[error("the model file is missing or is not a loadable GGML whisper model")]
    ModelMissing,
    #[error("audio does not satisfy the 16 kHz mono PCM16 contract")]
    BadSampleRate,
    #[error("the whisper backend is not compiled into this build or failed to run")]
    BackendUnavailable,
}

/// Reject any capture rate other than [`SAMPLE_RATE_HZ`] before handing audio
/// to [`transcribe_pcm16`]. Callers whose rate is statically 16 kHz need not
/// call this; it exists so `AsrError::BadSampleRate` is reachable without
/// widening the pinned `transcribe_pcm16(model_path, samples)` signature.
pub fn validate_sample_rate(sample_rate_hz: u32) -> Result<(), AsrError> {
    if sample_rate_hz == SAMPLE_RATE_HZ {
        Ok(())
    } else {
        Err(AsrError::BadSampleRate)
    }
}

/// Transcribe `samples_16k_mono` (16 kHz mono PCM16) with the local GGML
/// whisper model at `model_path`.
///
/// Feature OFF (the default build): the backend is not compiled in, so the
/// only result is `Err(AsrError::BackendUnavailable)` (plan step 6.2).
#[cfg(not(feature = "whisper"))]
pub fn transcribe_pcm16(_model_path: &str, _samples_16k_mono: &[i16]) -> Result<String, AsrError> {
    Err(AsrError::BackendUnavailable)
}

/// Feature ON: load the model from local disk (never download) and run the
/// CPU-only whisper.cpp pipeline. Failures collapse into the typed taxonomy —
/// the raw path and the transcript text never appear in any error or log.
#[cfg(feature = "whisper")]
pub fn transcribe_pcm16(model_path: &str, samples_16k_mono: &[i16]) -> Result<String, AsrError> {
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

    // Refuse an empty path before any FFI (plan step 6.2) and never fetch a
    // model: a missing or non-file path is the same typed error.
    if model_path.trim().is_empty() || !Path::new(model_path).is_file() {
        return Err(AsrError::ModelMissing);
    }

    // Empty capture: no samples → no speech. `full()` rejects an empty buffer
    // (it can fault inside whisper.cpp), so resolve it here as an empty
    // transcript rather than a misleading backend failure.
    if samples_16k_mono.is_empty() {
        return Ok(String::new());
    }

    let mut context_parameters = WhisperContextParameters::default();
    // CPU-only seam: whisper.cpp would otherwise probe for a GPU at load time.
    context_parameters.use_gpu(false);

    // A non-GGML or unreadable file fails here → typed `ModelMissing`.
    let context = WhisperContext::new_with_params(model_path, context_parameters)
        .map_err(|_| AsrError::ModelMissing)?;
    let mut state = context
        .create_state()
        .map_err(|_| AsrError::BackendUnavailable)?;

    let mut parameters = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    // Whisper's own stdout/stderr chatter is disabled: progress output must
    // never carry transcript text (plan binding "never log ... transcript").
    parameters.set_print_progress(false);
    parameters.set_print_realtime(false);
    parameters.set_print_special(false);

    let audio: Vec<f32> = samples_16k_mono
        .iter()
        .map(|&sample| f32::from(sample) / 32_768.0)
        .collect();

    state
        .full(parameters, &audio)
        .map_err(|_| AsrError::BackendUnavailable)?;

    let mut transcript = String::new();
    for segment in state.as_iter() {
        let text = segment
            .to_str_lossy()
            .map_err(|_| AsrError::BackendUnavailable)?;
        transcript.push_str(&text);
    }
    Ok(transcript)
}

/// Additive port adapter (plan rust-rewrite-phase14-local, step 14.4): the
/// infrastructure crate implements the APPLICATION port by delegating to the
/// pinned [`transcribe_pcm16`] free function — the seam signature is NOT
/// widened and NOTHING here enables the `whisper` feature.
///
/// Feature OFF (the default build): both entry points fail closed with
/// `AsrFailure::BackendUnavailable`, so `LocalEngine::start` refuses to arm
/// (D8: LOCAL is hidden WITH a reason instead of failing at record time).
/// Feature ON: `probe_backend` reports availability and transcribe runs the
/// CPU-only pipeline; the body is code-reviewed only in this workspace (the
/// feature build needs cmake + a C++ toolchain — honest `NOT RUN`).
pub struct WhisperCppAsr;

impl AsrEnginePort for WhisperCppAsr {
    /// Feature ON: the backend is compiled in, so the probe passes.
    #[cfg(feature = "whisper")]
    fn probe_backend(&self) -> Result<(), AsrFailure> {
        Ok(())
    }

    /// Feature OFF: the backend is absent from this build — typed verdict,
    /// never a panic and never a record-time crash.
    #[cfg(not(feature = "whisper"))]
    fn probe_backend(&self) -> Result<(), AsrFailure> {
        Err(AsrFailure::BackendUnavailable)
    }

    fn transcribe_pcm16(
        &self,
        model_path: &Path,
        samples_16k_mono: &[i16],
    ) -> Result<String, AsrFailure> {
        crate::transcribe_pcm16(&model_path.to_string_lossy(), samples_16k_mono)
            .map_err(map_asr_error)
    }
}

/// `AsrError` → `AsrFailure`, 1:1 (proposal a6-local §1: the adapter maps
/// without translation so no second error vocabulary appears). Both
/// taxonomies are string-free, so no path, audio, or transcript can travel
/// through the mapping (D11).
fn map_asr_error(error: AsrError) -> AsrFailure {
    match error {
        AsrError::ModelMissing => AsrFailure::ModelMissing,
        AsrError::BadSampleRate => AsrFailure::BadSampleRate,
        AsrError::BackendUnavailable => AsrFailure::BackendUnavailable,
    }
}
