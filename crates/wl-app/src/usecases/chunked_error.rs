//! Chunked-engine failure taxonomy — Python `llm_errors.py` copy-class parity
//! for the chunked slice (plan rust-rewrite-phase13-chunked, step 13.2 split).
//!
//! WHY its own module: the use case is orchestration; the error vocabulary is
//! a contract the UI renders later, and keeping the two apart holds BOTH
//! files under the 350-line gate without thinning either one's invariants.
//!
//! D11: every variant is string-free or user-safe English — no transcript
//! text, no prompt, no audio, no key material, and no provider body can ever
//! travel through this enum. `UnknownCleanupMode` renders its mode tag via
//! `safe_mode_tag` (HN-RS10-01).

use std::fmt;

use wl_domain::gemini_gate;
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::UnknownCleanupMode;

use super::cleanup::{transport_copy, Stage2Error};
use super::quota_gate::QuotaRefusal;

/// Chunked-engine failure taxonomy (A6 §4) — 1:1 with the Python message
/// CLASS each variant maps to, so the UI layer renders the copy later:
/// `NotStarted`→`EngineUnavailableError`, `MissingCredential`/`MissingModel`
/// →`LLMConfigError`, `UnknownCleanupMode`→`EngineUnavailableError("cleanup")`,
/// `ConsentRequired`→`ConsentRequiredError`, `PresenceUnreachable`
/// →`EngineUnavailableError(_OLLAMA_DOWN)`, `AudioTooLarge`→`LLMError`,
/// `EmptyRecording`/`UnexpectedResponse`→`LLMError`, `Transport`→
/// `LLMNetworkError`/`LLMAuthError`/`LLMError` by `ProviderReject` class,
/// `QuotaExhausted`→`LLMQuotaError` (llm_errors.py:40).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkedError {
    /// `process` before `start` or after `close` (Python `_require`).
    NotStarted,
    /// groq-whisper with a missing/empty `groq` key — fail-closed BEFORE any
    /// billable dispatch (U4/D6).
    MissingCredential,
    /// No usable model for the requested stage (Python `_require_model`).
    MissingModel,
    /// Cleanup mode outside `{cloud, local-ollama, off}` — fail closed.
    UnknownCleanupMode(UnknownCleanupMode),
    /// F-2: a Gemini-bound stage-2 route without consent (checked BEFORE any
    /// cloud call).
    ConsentRequired,
    /// The local cleanup endpoint did not answer — never a cloud fallback.
    PresenceUnreachable,
    /// H1: the WAV exceeds the dialect's cap, detected BEFORE base64.
    AudioTooLarge {
        /// Human-readable cap from the dialect table ("20 MB" / "7 MB").
        label: &'static str,
    },
    /// The recording shaped no sendable WAV (Python `transcribe_wav` guard).
    EmptyRecording,
    /// Provider exchange failure, classified by the adapter — never replayed
    /// (H6: the UI is the retry control).
    Transport(AttemptFailure<ProviderReject>),
    /// Response body did not match the expected shape or carried no text.
    UnexpectedResponse,
    /// D6 quota admission refused BEFORE dispatch (A3 R1): the blocking
    /// window's raw `reset_at` only — no transcript, no keys, no alternate
    /// engine, so failover is unrepresentable at the type level.
    QuotaExhausted {
        /// Raw counter timestamp of the blocking window (`0` = unknown).
        reset_at: i64,
    },
}

impl fmt::Display for ChunkedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChunkedError::NotStarted => formatter.write_str("Chunked engine was not started."),
            ChunkedError::MissingCredential => formatter.write_str(
                "Add your Groq API key in Settings before using Groq transcription.",
            ),
            ChunkedError::MissingModel => formatter.write_str(
                "No model is selected. Open Settings, fetch models, and choose one.",
            ),
            ChunkedError::UnknownCleanupMode(reason) => write!(formatter, "{reason}"),
            ChunkedError::ConsentRequired => formatter.write_str(gemini_gate::CONSENT_MESSAGE),
            ChunkedError::PresenceUnreachable => formatter.write_str(
                "Ollama is not running. Start it with 'ollama serve' (or install Ollama from \
                 ollama.com), or choose Cloud cleanup in Settings.",
            ),
            ChunkedError::AudioTooLarge { label } => write!(
                formatter,
                "The recording is too large to process (over {label}). Please record a shorter clip."
            ),
            ChunkedError::EmptyRecording => {
                formatter.write_str("The recording could not be read. Please try again.")
            }
            ChunkedError::Transport(failure) => formatter.write_str(transport_copy(failure)),
            ChunkedError::UnexpectedResponse => {
                formatter.write_str("The provider returned an unexpected response.")
            }
            // User-safe copy only: no transcript, no keys, no vendor name —
            // the enriched hint is composed later at the session/UI seam.
            ChunkedError::QuotaExhausted { .. } => {
                formatter.write_str("Quota exhausted — paused until the vendor reset.")
            }
        }
    }
}

impl std::error::Error for ChunkedError {}

/// The bound `wl_domain::finish_transcript` requires of the stage-2 error, so
/// an unknown cleanup mode fails closed instead of degrading to raw text
/// (NV-RS10-01).
impl From<UnknownCleanupMode> for ChunkedError {
    fn from(reason: UnknownCleanupMode) -> Self {
        ChunkedError::UnknownCleanupMode(reason)
    }
}

/// Shared stage-2 verdict → this taxonomy, so [`super::cleanup::run_stage2`]
/// stays engine-agnostic and every arm keeps its existing class and copy.
impl From<Stage2Error> for ChunkedError {
    fn from(failure: Stage2Error) -> Self {
        match failure {
            Stage2Error::UnknownMode(reason) => ChunkedError::UnknownCleanupMode(reason),
            Stage2Error::ConsentRequired => ChunkedError::ConsentRequired,
            Stage2Error::PresenceUnreachable => ChunkedError::PresenceUnreachable,
            Stage2Error::MissingModel => ChunkedError::MissingModel,
            Stage2Error::Transport(attempt) => ChunkedError::Transport(attempt),
            Stage2Error::UnexpectedResponse => ChunkedError::UnexpectedResponse,
        }
    }
}

/// Typed D6 refusal → this taxonomy, keeping the mapping one-lined (the
/// raw `reset_at` counter travels untouched — no vendor, no transcript).
impl From<QuotaRefusal> for ChunkedError {
    fn from(refusal: QuotaRefusal) -> Self {
        ChunkedError::QuotaExhausted {
            reset_at: refusal.reset_at,
        }
    }
}
