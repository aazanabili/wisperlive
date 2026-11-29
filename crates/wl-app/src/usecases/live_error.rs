//! Live failure taxonomy + the C1–C4 fail-closed preflight (plan
//! rust-rewrite-phase17-live; proposal a6-live §6) — Python `llm_errors`
//! classes + `dictation_session._require_cloud_live` (L383-401) mirror.
//!
//! WHY the gates live with the verdicts: Phase 1 has no session seam yet, so
//! the cloud driver's `start` calls [`cloud_preflight`] — every gate runs in
//! the Python ORDER (engine id → consent → key → transport) and each fails
//! closed BEFORE the next is consulted, all BEFORE any connection (§6).
//!
//! D11: every message is static, user-safe English — no transcript, no key,
//! no URL, and no vendor body can travel through these verdicts.

use std::fmt;
use std::sync::Arc;

use wl_domain::gemini_gate;
use wl_domain::gemini_gate::GEMINI_PROVIDER_ID;
use wl_domain::live::{LiveEngineKind, TransportFailure};
use wl_domain::require_gemini_route;

use crate::ports::live_stream::LiveEngineConfig;
use crate::ports::live_transport::{LiveTransportPort, GEMINI_LIVE_URL};

/// C1 — Python `_LIVE_SOON_MESSAGE` (L62), verbatim.
pub const LIVE_SOON_MESSAGE: &str =
    "This live engine arrives in a later update. Choose the Local live engine.";

/// C4 — Python `WS_TRANSPORT_MESSAGE` (L40) mirrored. Python tells the user
/// to `pip install websocket-client`; the Rust build has no pip, so the copy
/// states the same D8 fact (transport absent → engine hidden WITH a reason)
/// with an action that exists in THIS distribution.
pub const WS_TRANSPORT_MESSAGE: &str = "Live cloud dictation needs the realtime transport, which is not installed in this build. Choose the Local live engine.";

/// C3 key messages — Python L394-396, verbatim (one copy each, §6).
pub const GOOGLE_KEY_MESSAGE: &str = "Add your Google Gemini API key in Settings.";
pub const OPENAI_KEY_MESSAGE: &str = "Add your OpenAI API key in Settings.";

/// D6 degraded notice copy — Python L281-282, verbatim. The domain effect
/// carries only `NoticeKind` (D11); this driver-side const supplies the text
/// the session's sink renders.
pub const DEGRADED_MESSAGE: &str =
    "Live connection was lost — transcription stopped. Your recording will finish at stop.";

/// C6 local verdict — the copy class of `LocalError::BackendUnavailable`
/// (per-taxonomy precedent: chunked and local each carry the Ollama copy).
pub const LOCAL_BACKEND_MESSAGE: &str =
    "Local dictation is not available in this build (the local speech engine is not included).";

/// Thread-spawn failure copy (no Python analog: `threading.Thread.start`
/// leaks a raw `RuntimeError` there) — honest, typed instead of panicking.
pub const START_FAILED_MESSAGE: &str = "Live transcription could not start. Please try again.";

/// Live start-time verdicts (§6 gates C1–C6) — 1:1 with the Python message
/// CLASS each variant maps to: `EngineUnavailable` → `EngineUnavailableError`
/// (C1/C6), `TransportUnavailable` → the transport D8 verdict (C4),
/// `ConsentRequired` → `ConsentRequiredError` (C2), `MissingKey` →
/// `LLMConfigError` (C3), `Network` → `LLMNetworkError` (C5),
/// `ModelNotDownloaded` → `ModelNotDownloadedError` (C6b).
///
/// Payloads are only static copy, an engine id, a tier id, and a
/// `TransportFailure` type token (D11 — Python renders
/// `type(error).__name__` the same way): no key, no URL, no transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveStartError {
    EngineUnavailable {
        message: &'static str,
        reason: &'static str,
    },
    TransportUnavailable {
        reason: &'static str,
    },
    /// Unit verdict — `Display` reuses `gemini_gate::CONSENT_MESSAGE`
    /// (single copy; no URL/key, D11).
    ConsentRequired,
    MissingKey {
        engine: LiveEngineKind,
    },
    Network {
        engine: LiveEngineKind,
        failure: TransportFailure,
    },
    ModelNotDownloaded {
        model_id: String,
    },
}

impl fmt::Display for LiveStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiveStartError::EngineUnavailable { message, .. } => formatter.write_str(message),
            LiveStartError::TransportUnavailable { .. } => formatter.write_str(WS_TRANSPORT_MESSAGE),
            LiveStartError::ConsentRequired => formatter.write_str(gemini_gate::CONSENT_MESSAGE),
            LiveStartError::MissingKey { engine } => formatter.write_str(match engine {
                LiveEngineKind::GeminiLive => GOOGLE_KEY_MESSAGE,
                LiveEngineKind::OpenAiRealtime => OPENAI_KEY_MESSAGE,
            }),
            LiveStartError::Network { engine, failure } => write!(
                formatter,
                "Could not connect to {} ({}). Check your network and API key, then try again.",
                engine.as_str(),
                failure.as_str()
            ),
            LiveStartError::ModelNotDownloaded { model_id } => write!(
                formatter,
                "The local model '{model_id}' is not downloaded yet. Open Settings > Models to download it before recording."
            ),
        }
    }
}

impl std::error::Error for LiveStartError {}

/// Session-facing umbrella (llm_errors' `LLMError` role): today EVERY live
/// failure is a start verdict — `push_audio`/`flush`/`close` are total
/// (Python parity, §7) — so the future session seam catches ONE family and
/// runtime classes can join later without a new type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveError {
    Start(LiveStartError),
}

impl From<LiveStartError> for LiveError {
    fn from(start: LiveStartError) -> Self {
        LiveError::Start(start)
    }
}

impl fmt::Display for LiveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiveError::Start(start) => write!(formatter, "{start}"),
        }
    }
}

impl std::error::Error for LiveError {}

/// §6 C1→C4 fail-closed order — Python `_require_cloud_live` (L383-401)
/// verbatim: engine id → consent (U2, Gemini only; C7 leaves
/// `openai-realtime` untouched) → least-privilege key → transport probe.
/// Every gate runs before the next and NONE opens a connection (C4 probes
/// only). Returns the resolved kind plus the RAW key — the driver trims it
/// at use exactly like Python's `start` does (L106 `.strip()`).
pub fn cloud_preflight(
    engine_id: &str,
    config: &LiveEngineConfig,
    transport: Option<&Arc<dyn LiveTransportPort>>,
) -> Result<(LiveEngineKind, String), LiveStartError> {
    // C1: unknown ids never coerce into a kind (N1) — fail closed.
    let kind = LiveEngineKind::from_id(engine_id).ok_or(LiveStartError::EngineUnavailable {
        message: LIVE_SOON_MESSAGE,
        reason: "phase not shipped",
    })?;
    // C2: consent FIRST for the Gemini live engine (U2/F-2 — the provider id
    // alone proves the route is Gemini-bound; the live URL host double-checks it).
    if kind == LiveEngineKind::GeminiLive {
        require_gemini_route(GEMINI_PROVIDER_ID, GEMINI_LIVE_URL, config.gemini_enabled)
            .map_err(|_| LiveStartError::ConsentRequired)?;
    }
    // C3: least-privilege key (A3 s2.2) — ONE vendor slot per engine.
    let key = config
        .api_keys
        .get(kind.key_slot())
        .cloned()
        .unwrap_or_default();
    if key.is_empty() {
        return Err(LiveStartError::MissingKey { engine: kind });
    }
    // C4: absent adapter fails closed; a present one is probed BEFORE any open.
    let transport = transport.ok_or(LiveStartError::TransportUnavailable {
        reason: "no realtime transport adapter in this build",
    })?;
    transport
        .probe()
        .map_err(|_| LiveStartError::TransportUnavailable {
            reason: "transport probe failed",
        })?;
    Ok((kind, key))
}
