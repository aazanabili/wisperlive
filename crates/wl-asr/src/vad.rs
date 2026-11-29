//! Silero-VAD v5 ONNX `VadScorerPort` adapter (`Phase 23-Local`, D7/D8).
//!
//! * Feature `silero-vad` stays OFF by default (`BackendUnavailable` fail-closed).
//! * Enforces `VerifiedModelStorePort::locate_verified_silero` BEFORE initializing
//!   ONNX Runtime or loading `silero_vad.onnx` (D7: zero auto-download).
//! * Carries Silero v5's 64-sample tail context + `[2, 1, 128]` recurrent state
//!   inside `&mut self` across consecutive 512-sample 16 kHz frames.
//! * D11 redaction: `Debug` prints `ready: bool` only; errors are static unit variants.

use std::fmt;
use std::path::Path;

use thiserror::Error;
use wl_app::{ModelManifest, VadScorerPort, VerifiedModelStorePort};

#[cfg(feature = "silero-vad")]
use crate::silero_backend::{load_silero_backend, SileroBackend};

/// Expected Silero-VAD window size at 16 kHz (`vad_segmenter.WINDOW_SAMPLES`).
pub const VAD_WINDOW_SAMPLES: usize = 512;

/// Typed Silero-VAD initialization/execution errors (D11-safe static copy).
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum VadError {
    #[error("the Silero-VAD ONNX backend is not compiled into this build")]
    BackendUnavailable,
    #[error("silero_vad.onnx is missing or failed integrity verification")]
    ModelMissing,
    #[error("ONNX Runtime shared library could not be loaded")]
    RuntimeLoadFailed,
    #[error("Silero-VAD ONNX session creation or inference failed")]
    InferenceFailed,
}

/// Stateful `VadScorerPort` backed by dynamic ONNX Runtime + verified `silero_vad.onnx`.
pub struct SileroVadScorer {
    #[cfg(feature = "silero-vad")]
    backend: SileroBackend,
    #[cfg(not(feature = "silero-vad"))]
    _disabled: (),
}

impl SileroVadScorer {
    /// Whether the `silero-vad` feature is compiled into this build.
    pub fn probe_backend() -> Result<(), VadError> {
        #[cfg(feature = "silero-vad")]
        {
            Ok(())
        }
        #[cfg(not(feature = "silero-vad"))]
        {
            Err(VadError::BackendUnavailable)
        }
    }

    /// Construct a `SileroVadScorer` ONLY after `VerifiedModelStorePort` verifies
    /// `silero_vad.onnx` SHA-256 and exact byte size against `manifest`.
    #[cfg(not(feature = "silero-vad"))]
    pub fn from_verified_store(
        _store_dir: &Path,
        _store: &dyn VerifiedModelStorePort,
        _manifest: &ModelManifest,
        _dylib_path: Option<&Path>,
    ) -> Result<Self, VadError> {
        Err(VadError::BackendUnavailable)
    }

    /// Construct a `SileroVadScorer` ONLY after `VerifiedModelStorePort` verifies
    /// `silero_vad.onnx` SHA-256 and exact byte size against `manifest`.
    #[cfg(feature = "silero-vad")]
    pub fn from_verified_store(
        store_dir: &Path,
        store: &dyn VerifiedModelStorePort,
        manifest: &ModelManifest,
        dylib_path: Option<&Path>,
    ) -> Result<Self, VadError> {
        let model_path = store
            .locate_verified_silero(store_dir, manifest)
            .map_err(|_| VadError::ModelMissing)?;
        let backend = load_silero_backend(&model_path, dylib_path)?;
        Ok(Self { backend })
    }

    /// Zero internal Silero v5 tail context and recurrent hidden state.
    pub fn reset_state(&mut self) {
        #[cfg(feature = "silero-vad")]
        self.backend.reset_state();
    }

    /// True iff compiled with `silero-vad` and holding a loaded ONNX session.
    pub fn is_ready(&self) -> bool {
        cfg!(feature = "silero-vad")
    }
}

impl fmt::Debug for SileroVadScorer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SileroVadScorer")
            .field("ready", &self.is_ready())
            .finish()
    }
}

impl VadScorerPort for SileroVadScorer {
    #[cfg(not(feature = "silero-vad"))]
    fn score_window(&mut self, _samples_512: &[f32]) -> f32 {
        0.0
    }

    #[cfg(feature = "silero-vad")]
    fn score_window(&mut self, samples_512: &[f32]) -> f32 {
        if samples_512.len() != VAD_WINDOW_SAMPLES {
            return 0.0;
        }
        let raw = self.backend.score_window(samples_512).unwrap_or(0.0);
        if raw.is_finite() {
            raw.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}
