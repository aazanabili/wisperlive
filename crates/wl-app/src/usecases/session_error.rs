//! Session error taxonomies, object-safe port wrappers, worker segment trait,
//! and config projections (`dictation_session.py` / A6 s1.2 / D11 parity).

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use wl_domain::gemini_gate;
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::{EmissionOut, SegmentIn, SessionConfig, Value};

use crate::ports::live_stream::LiveEngineConfig;
use crate::ports::{AsrEnginePort, AsrFailure, PresenceError, ProviderGatewayPort, RecorderError};
use crate::usecases::chunked_engine::{ChunkedEngineConfig, ChunkedError};
use crate::usecases::cleanup::transport_copy;
use crate::usecases::live_error::{LiveStartError, LIVE_SOON_MESSAGE, WS_TRANSPORT_MESSAGE};
use crate::usecases::local_engine::{LocalEngineConfig, LocalError};

const LOCAL_EXTRAS_MESSAGE: &str =
    "Local dictation is not available in this build (the local speech engine is not included).";

/// Object-safe wrapper forwarding [`ProviderGatewayPort`] through an `Arc`.
pub struct ArcGateway(pub Arc<dyn ProviderGatewayPort + Send + Sync>);

impl ProviderGatewayPort for ArcGateway {
    fn chat_completion(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        payload: &Value,
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        self.0.chat_completion(base_url, api_key, payload)
    }

    fn transcribe_multipart(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        fields: &[(&str, &str)],
        file_part: (&str, &str, &str, &[u8]),
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        self.0
            .transcribe_multipart(base_url, api_key, fields, file_part)
    }

    fn probe_presence(&self, base_url: &str, timeout: Duration) -> Result<(), PresenceError> {
        self.0.probe_presence(base_url, timeout)
    }
}

/// Object-safe wrapper forwarding [`AsrEnginePort`] through an `Arc`.
pub struct ArcAsr(pub Arc<dyn AsrEnginePort + Send + Sync>);

impl AsrEnginePort for ArcAsr {
    fn probe_backend(&self) -> Result<(), AsrFailure> {
        self.0.probe_backend()
    }

    fn transcribe_pcm16(
        &self,
        model_path: &Path,
        samples_16k_mono: &[i16],
    ) -> Result<String, AsrFailure> {
        self.0.transcribe_pcm16(model_path, samples_16k_mono)
    }
}

/// Uniform segment-engine failure mapped into session disposition / notices (D11-safe).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEngineError {
    QuotaExhausted { reset_at: i64 },
    Config(&'static str),
    UnitError { kind: &'static str, detail: String },
    Fatal(&'static str),
}

impl SessionEngineError {
    pub fn from_chunked(err: ChunkedError) -> Self {
        match err {
            ChunkedError::QuotaExhausted { reset_at } => Self::QuotaExhausted { reset_at },
            ChunkedError::MissingCredential | ChunkedError::MissingModel => {
                Self::Config("ChunkedError")
            }
            ChunkedError::Transport(failure) => Self::UnitError {
                kind: "LLMError",
                detail: transport_copy(&failure).to_owned(),
            },
            ChunkedError::ConsentRequired => Self::UnitError {
                kind: "ConsentRequiredError",
                detail: gemini_gate::CONSENT_MESSAGE.to_owned(),
            },
            _ => Self::UnitError {
                kind: "ChunkedError",
                detail: err.to_string(),
            },
        }
    }

    pub fn from_local(err: LocalError) -> Self {
        match err {
            LocalError::QuotaExhausted { reset_at } => Self::QuotaExhausted { reset_at },
            LocalError::MissingModel => Self::Config("LocalError"),
            LocalError::ConsentRequired => Self::UnitError {
                kind: "ConsentRequiredError",
                detail: gemini_gate::CONSENT_MESSAGE.to_owned(),
            },
            _ => Self::UnitError {
                kind: "LocalError",
                detail: err.to_string(),
            },
        }
    }
}

/// Injectable worker-side segment processor abstraction (used by custom fakes).
pub trait SessionSegmentEngine: Send {
    fn process(&mut self, segment: &SegmentIn) -> Result<Vec<EmissionOut>, SessionEngineError>;
    fn close(&mut self);
}

/// Hard fail-closed pre-record verdicts (`dictation_session.preflight` parity, D11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionPreflightError {
    OllamaUnreachable,
    ConsentRequired,
    MissingKey(&'static str),
    InvalidCustomChunkedEngine,
    MissingProviderConfig,
    LocalBackendUnavailable,
    TransportUnavailable,
    UnsupportedLiveEngine,
    ModelNotDownloaded {
        model_id: String,
    },
    /// HN-RS23-07 (Design A): the local path must never construct an unverified
    /// engine — missing `VerifiedModelStorePort` wiring fails closed as a typed
    /// error instead of silently downgrading to `LocalEngine::new`.
    VerifiedModelStoreRequired,
}

impl fmt::Display for SessionPreflightError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OllamaUnreachable => formatter.write_str(
                "Ollama is not running. Start it with 'ollama serve' (or install Ollama from \
                 ollama.com), or choose Cloud cleanup in Settings.",
            ),
            Self::ConsentRequired => formatter.write_str(gemini_gate::CONSENT_MESSAGE),
            Self::MissingKey(msg) => formatter.write_str(msg),
            Self::InvalidCustomChunkedEngine => formatter.write_str(
                "Set the chunked engine to your current provider or a preset in Settings.",
            ),
            Self::MissingProviderConfig => formatter
                .write_str("Open Settings and set the provider URL and model before recording."),
            Self::LocalBackendUnavailable => formatter.write_str(LOCAL_EXTRAS_MESSAGE),
            Self::TransportUnavailable => formatter.write_str(WS_TRANSPORT_MESSAGE),
            Self::UnsupportedLiveEngine => formatter.write_str(LIVE_SOON_MESSAGE),
            Self::ModelNotDownloaded { model_id } => write!(
                formatter,
                "The local model '{model_id}' is not downloaded yet. Open Settings > Models to \
                 download it before recording."
            ),
            Self::VerifiedModelStoreRequired => {
                formatter.write_str("local models require verified store wiring")
            }
        }
    }
}

impl std::error::Error for SessionPreflightError {}

/// Unified start error rendered cleanly on status line on `maybe_start` failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStartError {
    Preflight(SessionPreflightError),
    Local(LocalError),
    Chunked(ChunkedError),
    Live(LiveStartError),
    Recorder(RecorderError),
}

impl fmt::Display for SessionStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preflight(err) => write!(formatter, "{err}"),
            Self::Local(err) => write!(formatter, "{err}"),
            Self::Chunked(err) => write!(formatter, "{err}"),
            Self::Live(err) => write!(formatter, "{err}"),
            Self::Recorder(err) => write!(formatter, "{err}"),
        }
    }
}

impl std::error::Error for SessionStartError {}

/// Project `ChunkedEngineConfig` from the immutable [`SessionConfig`].
pub fn chunked_config_from(config: &SessionConfig) -> ChunkedEngineConfig {
    ChunkedEngineConfig {
        chunked_engine: config.chunked_engine.clone(),
        chunked_asr_model: config.chunked_asr_model.clone(),
        provider_id: config.provider_id.clone(),
        provider_base_url: config.provider_base_url.clone(),
        dialect: config.dialect.clone(),
        transcription_model: config.transcription_model.clone(),
        post_model: config.post_model.clone(),
        cleanup_mode: config.cleanup_mode.clone(),
        cleanup_model: config.cleanup_model.clone(),
        target_language: config.target_language.clone(),
        gemini_enabled: config.gemini_enabled,
        api_keys: config.api_keys.clone(),
    }
}

/// Project `LocalEngineConfig` from the immutable [`SessionConfig`].
pub fn local_config_from(config: &SessionConfig) -> LocalEngineConfig {
    LocalEngineConfig {
        model_size: config.model_size.clone(),
        model_store_dir: config.model_store_dir.clone(),
        cleanup_mode: config.cleanup_mode.clone(),
        cleanup_model: config.cleanup_model.clone(),
        post_model: config.post_model.clone(),
        target_language: config.target_language.clone(),
        provider_id: config.provider_id.clone(),
        provider_base_url: config.provider_base_url.clone(),
        gemini_enabled: config.gemini_enabled,
        api_keys: config.api_keys.clone(),
    }
}

/// Project `LiveEngineConfig` from the immutable [`SessionConfig`].
pub fn live_config_from(config: &SessionConfig) -> LiveEngineConfig {
    LiveEngineConfig {
        model_size: config.model_size.clone(),
        gemini_enabled: config.gemini_enabled,
        api_keys: config.api_keys.clone(),
    }
}
