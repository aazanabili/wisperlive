//! Outbound ASR engine port (plan rust-rewrite-phase14-local, step 14.2) —
//! the ONE seam through which an on-device transcription backend is reached.
//!
//! WHY a port: `LocalEngine` orchestrates consent, RTF measurement, and the
//! cleanup policy with zero knowledge of whisper.cpp, so the use case is
//! headlessly testable through a scripted fake and the dependency direction
//! stays `wl-asr -> wl-app -> wl-domain` (the adapter crate implements THIS
//! trait, mirroring `wl-http::HttpGateway` and `ProviderGatewayPort`).
//!
//! D11 by construction: the failure vocabulary [`AsrFailure`] is string-free
//! — no path, no transcript, and no audio can travel through it. The model
//! path is a borrowed argument (never stored, never logged) and the returned
//! transcript is the raw stage-1 product `finish_transcript` owns from there.

use std::fmt;
use std::path::Path;

/// Why a transcribe/probe call failed — a 1:1 projection of
/// `wl_asr::AsrError` so the adapter maps without translation (same three
/// outcomes, no second error vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsrFailure {
    /// The model file is missing or is not a loadable GGML whisper model
    /// (also the verdict for a store populated only by CT2 artifacts).
    ModelMissing,
    /// The capture does not satisfy the 16 kHz mono PCM16 contract
    /// (unreachable via the typed `SegmentIn` path; kept for parity).
    BadSampleRate,
    /// The backend is not compiled into this build (feature `whisper` OFF)
    /// or failed to run — the D8 verdict that hides LOCAL WITH a reason.
    BackendUnavailable,
}

impl fmt::Display for AsrFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            AsrFailure::ModelMissing => {
                "the model file is missing or is not a loadable GGML whisper model"
            }
            AsrFailure::BadSampleRate => "audio does not satisfy the 16 kHz mono PCM16 contract",
            AsrFailure::BackendUnavailable => {
                "the whisper backend is not compiled into this build or failed to run"
            }
        })
    }
}

impl std::error::Error for AsrFailure {}

/// On-device ASR seam (A6 s1.3): probe FIRST so a build without the backend
/// fails before any session state is armed, then transcribe ONE 16 kHz mono
/// unit to raw text in the spoken language (translation belongs to stage 2,
/// D2 — independent units, no drift).
pub trait AsrEnginePort {
    /// Backend availability (D8 mirror: LOCAL is hidden WITH a reason
    /// instead of failing at record time). `Err` must leave the engine
    /// NOT started.
    fn probe_backend(&self) -> Result<(), AsrFailure>;

    /// 16 kHz mono PCM16 samples → raw transcript (spoken language,
    /// auto-detect). `model_path` names an already-resolved GGML file —
    /// the store is never touched, created, or fetched here (D7).
    fn transcribe_pcm16(
        &self,
        model_path: &Path,
        samples_16k_mono: &[i16],
    ) -> Result<String, AsrFailure>;
}
