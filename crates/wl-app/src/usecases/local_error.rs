//! Local-engine failure taxonomy — Python `llm_errors.py` copy-class parity
//! for the local slice (plan rust-rewrite-phase14-local, step 14.3).
//!
//! WHY its own module: `LocalEngine` is orchestration; the error vocabulary
//! is a contract the UI renders later, and keeping them apart holds BOTH
//! files under the 350-line gate without thinning either one's invariants.
//!
//! D11: every variant is string-free or user-safe English — no transcript
//! text, no prompt, no audio, no key material, and no path can travel
//! through this enum. Payloads are only `model_id` (a static tier constant
//! from the domain table (`whisper-base`/`whisper-small`), Python parity) and
//! `reset_at` (a raw counter timestamp, D6 refusal).

use std::fmt;

use wl_domain::gemini_gate;
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::UnknownCleanupMode;

use crate::ports::AsrFailure;

use super::cleanup::{transport_copy, Stage2Error};
use super::quota_gate::QuotaRefusal;

/// Local-engine failure taxonomy (A6 §4) — 1:1 with the Python message
/// CLASS each variant maps to, so the UI layer renders the copy later:
/// `NotStarted`→`EngineUnavailableError("Local engine was not started.")`,
/// `BackendUnavailable`→`EngineUnavailableError(engine_id="local")`,
/// `ModelNotDownloaded`→`ModelNotDownloadedError`, `BadSampleRate`→typed
/// format error (no Python analog), `UnknownCleanupMode`
/// →`EngineUnavailableError("cleanup")` (mode tag via `safe_mode_tag`,
/// HN-RS10-01), `ConsentRequired`→`ConsentRequiredError`,
/// `PresenceUnreachable`→`EngineUnavailableError(_OLLAMA_DOWN)`,
/// `MissingModel`→`LLMConfigError`, `Transport`→`LLMNetworkError`/
/// `LLMAuthError`/`LLMError` by `ProviderReject` class, `UnexpectedResponse`
/// →`LLMError`, `QuotaExhausted`→`LLMQuotaError` (llm_errors.py:40).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalError {
    /// `process` before `start` or after `close` (Python `_require`).
    NotStarted,
    /// The whisper backend is absent from this build (feature `whisper`
    /// OFF) or failed to run — D8: LOCAL is hidden WITH a reason instead of
    /// failing at record time, and the engine stays NOT started.
    BackendUnavailable,
    /// The resolved model file is absent from the verified local store (D7:
    /// never fetched here) — also the process-time verdict when a file that
    /// passed `start` turns out missing or damaged at first decode.
    ModelNotDownloaded {
        /// Static tier constant from the domain table (never a path).
        model_id: String,
    },
    /// The capture violated the 16 kHz mono PCM16 contract (unreachable via
    /// the typed `SegmentIn` path; kept for the `AsrFailure` mapping table).
    BadSampleRate,
    /// Cleanup mode outside `{cloud, local-ollama, off}` — fail closed.
    UnknownCleanupMode(UnknownCleanupMode),
    /// F-2: a Gemini-bound stage-2 route without consent (checked BEFORE
    /// any ASR or gateway dispatch).
    ConsentRequired,
    /// The local cleanup endpoint did not answer — never a cloud fallback.
    PresenceUnreachable,
    /// No usable cleanup model for the requested stage (Python
    /// `_require_model`).
    MissingModel,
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

impl fmt::Display for LocalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LocalError::NotStarted => formatter.write_str("Local engine was not started."),
            LocalError::BackendUnavailable => formatter.write_str(
                "Local dictation is not available in this build (the local speech engine is \
                 not included).",
            ),
            // One variant serves both call sites: start-time absence and the
            // process-time `AsrFailure::ModelMissing` "missing or damaged"
            // verdict (divergence §6.5), so both wordings are carried and
            // the Settings instruction survives either path.
            LocalError::ModelNotDownloaded { model_id } => write!(
                formatter,
                "The local model '{model_id}' is not downloaded yet, or its file is missing or \
                 damaged. Open Settings > Models to download it before recording."
            ),
            LocalError::BadSampleRate => {
                formatter.write_str("audio does not satisfy the 16 kHz mono PCM16 contract")
            }
            LocalError::UnknownCleanupMode(reason) => write!(formatter, "{reason}"),
            LocalError::ConsentRequired => formatter.write_str(gemini_gate::CONSENT_MESSAGE),
            LocalError::PresenceUnreachable => formatter.write_str(
                "Ollama is not running. Start it with 'ollama serve' (or install Ollama from \
                 ollama.com), or choose Cloud cleanup in Settings.",
            ),
            LocalError::MissingModel => formatter
                .write_str("No model is selected. Open Settings, fetch models, and choose one."),
            LocalError::Transport(failure) => formatter.write_str(transport_copy(failure)),
            LocalError::UnexpectedResponse => {
                formatter.write_str("The provider returned an unexpected response.")
            }
            // User-safe copy only: no transcript, no keys, no vendor name —
            // the enriched hint is composed later at the session/UI seam.
            LocalError::QuotaExhausted { .. } => {
                formatter.write_str("Quota exhausted — paused until the vendor reset.")
            }
        }
    }
}

impl std::error::Error for LocalError {}

/// The bound `wl_domain::finish_transcript` requires of the stage-2 error,
/// so an unknown cleanup mode fails closed instead of degrading to raw text
/// (NV-RS10-01).
impl From<UnknownCleanupMode> for LocalError {
    fn from(reason: UnknownCleanupMode) -> Self {
        LocalError::UnknownCleanupMode(reason)
    }
}

/// Shared stage-2 verdict → this taxonomy, preserving each class's copy.
impl From<Stage2Error> for LocalError {
    fn from(failure: Stage2Error) -> Self {
        match failure {
            Stage2Error::UnknownMode(reason) => LocalError::UnknownCleanupMode(reason),
            Stage2Error::ConsentRequired => LocalError::ConsentRequired,
            Stage2Error::PresenceUnreachable => LocalError::PresenceUnreachable,
            Stage2Error::MissingModel => LocalError::MissingModel,
            Stage2Error::Transport(attempt) => LocalError::Transport(attempt),
            Stage2Error::UnexpectedResponse => LocalError::UnexpectedResponse,
        }
    }
}

/// Typed D6 refusal → this taxonomy, keeping the mapping one-lined (the raw
/// `reset_at` counter travels untouched — no vendor, no transcript).
impl From<QuotaRefusal> for LocalError {
    fn from(refusal: QuotaRefusal) -> Self {
        LocalError::QuotaExhausted {
            reset_at: refusal.reset_at,
        }
    }
}

impl LocalError {
    /// Project the ASR seam's failure onto this taxonomy at `process` time
    /// (proposal a6-local §5(o): a 3-case mapping table). `model_id` is the
    /// already-resolved static tier constant — D11: no path, transcript, or
    /// audio can enter here.
    pub fn from_asr(failure: AsrFailure, model_id: &str) -> LocalError {
        match failure {
            AsrFailure::ModelMissing => LocalError::ModelNotDownloaded {
                model_id: model_id.to_owned(),
            },
            AsrFailure::BadSampleRate => LocalError::BadSampleRate,
            AsrFailure::BackendUnavailable => LocalError::BackendUnavailable,
        }
    }
}
