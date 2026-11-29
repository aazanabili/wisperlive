//! Stage-2 (cleanup/translation) home — the ONE copy of the second billable
//! call for every engine (plan rust-rewrite-phase14-local, step 14.2; one-
//! copy rule). Python `chunked_engine._cleanup` + `polish_engine` parity.
//!
//! WHY extraction: `ChunkedEngine` and `LocalEngine` must run the IDENTICAL
//! consent → presence → dispatch policy, so the bodies moved here VERBATIM
//! and each engine delegates through [`run_stage2`]. The gateway stays
//! injected ([`ProviderGatewayPort`]) — this module opens no socket, and the
//! billable `POST`s run exactly once per segment behind the adapter (H6: the
//! UI is the retry control).
//!
//! D11: [`Stage2Config`] is a borrowed, string-only projection (the key map
//! arrives by reference and is never copied or printed), and [`Stage2Error`]
//! carries no URL, key, prompt, or response body — only class verdicts the
//! engines render through their own copy tables.

use std::collections::BTreeMap;
use std::time::Duration;

use wl_domain::gemini_gate;
use wl_domain::response::completion_text;
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::wire;
use wl_domain::UnknownCleanupMode;

use crate::ports::ProviderGatewayPort;

use super::chunked_engine::ChunkedEngineConfig;
use super::local_engine::LocalEngineConfig;

/// Python `polish_engine.OLLAMA_BASE_URL` — the local cleanup endpoint; also
/// the presence-probe target (a constant, never derived from cloud config).
pub const OLLAMA_BASE_URL: &str = "http://localhost:11434/v1";

/// Python `require_ollama(timeout=2.0)` — ONE bounded GET before any local
/// stage-2 call; `Err` is typed and actionable, never a cloud fallback (D6).
const OLLAMA_PRESENCE_TIMEOUT: Duration = Duration::from_secs(2);

/// Borrowed projection of whichever engine config stage 2 reads — both
/// engine configs build it through `stage2_config(&self)`, so the dispatch
/// below has exactly ONE shape to consume (no second `SessionConfig`).
pub struct Stage2Config<'a> {
    /// `"off"` | `"cloud"` | `"local-ollama"` (D2); `"off"` never reaches
    /// [`run_stage2`] (the domain `finish_transcript` policy dispatches).
    pub cleanup_mode: &'a str,
    /// `""` = inherit `post_model`.
    pub cleanup_model: &'a str,
    pub post_model: &'a str,
    pub provider_id: &'a str,
    pub provider_base_url: &'a str,
    pub target_language: &'a str,
    /// U2 snapshot consent, already literal-`true` OR-ed upstream (M20).
    pub gemini_enabled: bool,
    /// Decrypted least-privilege keys for this session — referenced, never
    /// owned or rendered (D11).
    pub api_keys: &'a BTreeMap<String, String>,
}

impl ChunkedEngineConfig {
    /// Stage-2 view of the chunked input projection (proposal a6-local §2).
    pub fn stage2_config(&self) -> Stage2Config<'_> {
        Stage2Config {
            cleanup_mode: &self.cleanup_mode,
            cleanup_model: &self.cleanup_model,
            post_model: &self.post_model,
            provider_id: &self.provider_id,
            provider_base_url: &self.provider_base_url,
            target_language: &self.target_language,
            gemini_enabled: self.gemini_enabled,
            api_keys: &self.api_keys,
        }
    }
}

impl LocalEngineConfig {
    /// Stage-2 view of the local input projection (proposal a6-local §2).
    pub fn stage2_config(&self) -> Stage2Config<'_> {
        Stage2Config {
            cleanup_mode: &self.cleanup_mode,
            cleanup_model: &self.cleanup_model,
            post_model: &self.post_model,
            provider_id: &self.provider_id,
            provider_base_url: &self.provider_base_url,
            target_language: &self.target_language,
            gemini_enabled: self.gemini_enabled,
            api_keys: &self.api_keys,
        }
    }
}

/// Stage-2 verdicts — class-only, 1:1 with the Python message classes each
/// engine maps onto its own taxonomy (`ChunkedError`/`LocalError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage2Error {
    /// Cleanup mode outside `{cloud, local-ollama, off}` — fail closed
    /// (defensive arm mirroring Python `_cleanup`; normally caught earlier
    /// by the domain `finish_transcript` dispatch).
    UnknownMode(UnknownCleanupMode),
    /// F-2: a Gemini-bound route without consent, checked BEFORE any call.
    ConsentRequired,
    /// The local cleanup endpoint did not answer — never a cloud fallback.
    PresenceUnreachable,
    /// No usable cleanup model (Python `_require_model`).
    MissingModel,
    /// Provider exchange failure, classified by the adapter — never replayed.
    Transport(AttemptFailure<ProviderReject>),
    /// Response body did not match the expected shape or carried no text.
    UnexpectedResponse,
}

impl From<UnknownCleanupMode> for Stage2Error {
    fn from(reason: UnknownCleanupMode) -> Self {
        Stage2Error::UnknownMode(reason)
    }
}

/// User-safe description for any [`Stage2Error`] (D11 clean; reuses `transport_copy`
/// and `CONSENT_MESSAGE` so copy stays single-source across engines and Polish).
pub fn stage2_error_copy(error: &Stage2Error) -> String {
    match error {
        Stage2Error::UnknownMode(reason) => reason.to_string(),
        Stage2Error::ConsentRequired => gemini_gate::CONSENT_MESSAGE.to_owned(),
        Stage2Error::PresenceUnreachable => {
            "Ollama is not running. Start it with 'ollama serve' (or install Ollama from \
             ollama.com), or choose Cloud cleanup in Settings."
                .to_owned()
        }
        Stage2Error::MissingModel => {
            "No model is selected. Open Settings, fetch models, and choose one.".to_owned()
        }
        Stage2Error::Transport(failure) => transport_copy(failure).to_owned(),
        Stage2Error::UnexpectedResponse => {
            "The provider returned an unexpected response.".to_owned()
        }
    }
}

/// D2 stage-2 dispatch for BOTH engines — only ever reached for
/// `cloud`/`local-ollama` (`wl_domain::finish_transcript` owns that gate);
/// any other mode fails closed instead of guessing a route.
pub fn run_stage2<G: ProviderGatewayPort>(
    gateway: &G,
    config: &Stage2Config<'_>,
    raw: &str,
) -> Result<String, Stage2Error> {
    match config.cleanup_mode {
        "cloud" => stage2_cloud(gateway, config, raw),
        "local-ollama" => stage2_local(gateway, config, raw),
        other => Err(Stage2Error::UnknownMode(UnknownCleanupMode::new(other))),
    }
}

/// `local-ollama`: presence probe → model check → keyless POST (the exact
/// Python argument-evaluation order; D6: probe failure NEVER falls back
/// to cloud).
fn stage2_local<G: ProviderGatewayPort>(
    gateway: &G,
    config: &Stage2Config<'_>,
    raw: &str,
) -> Result<String, Stage2Error> {
    gateway
        .probe_presence(OLLAMA_BASE_URL, OLLAMA_PRESENCE_TIMEOUT)
        .map_err(|_| Stage2Error::PresenceUnreachable)?;
    let configured = if config.cleanup_model.is_empty() {
        config.post_model
    } else {
        config.cleanup_model
    };
    let model = configured.trim();
    if model.is_empty() {
        return Err(Stage2Error::MissingModel);
    }
    let payload = wire::post_process_payload(model, raw, Some(config.target_language));
    let response = gateway
        .chat_completion(OLLAMA_BASE_URL, None, &payload)
        .map_err(Stage2Error::Transport)?;
    completion_text(&response).map_err(|_| Stage2Error::UnexpectedResponse)
}

/// `cloud`: F-2 consent gate BEFORE any request, then the classic stage-2
/// call (translation preserved). Errors propagate verbatim.
fn stage2_cloud<G: ProviderGatewayPort>(
    gateway: &G,
    config: &Stage2Config<'_>,
    raw: &str,
) -> Result<String, Stage2Error> {
    gemini_gate::require_gemini_route(
        config.provider_id,
        config.provider_base_url,
        config.gemini_enabled,
    )
    .map_err(|_| Stage2Error::ConsentRequired)?;
    let model = config.post_model.trim();
    if model.is_empty() {
        return Err(Stage2Error::MissingModel);
    }
    let payload = wire::post_process_payload(model, raw, Some(config.target_language));
    let api_key = config.api_keys.get(config.provider_id).map(String::as_str);
    let response = gateway
        .chat_completion(config.provider_base_url, api_key, &payload)
        .map_err(Stage2Error::Transport)?;
    completion_text(&response).map_err(|_| Stage2Error::UnexpectedResponse)
}

/// User-safe class-mapped copy for a transport verdict (Python surfaces the
/// same three classes) — the SINGLE copy shared by `ChunkedError` and
/// `LocalError` Displays (proposal a6-local §2). String-free by
/// construction: the verdict carries no URL, key, or body (D11).
pub fn transport_copy(failure: &AttemptFailure<ProviderReject>) -> &'static str {
    match failure {
        AttemptFailure::Definitive(ProviderReject::HttpStatus(401 | 403)) => {
            "Authentication failed. Check the API key in Settings."
        }
        AttemptFailure::Transport(ProviderReject::Timeout) => {
            "The provider timed out. Check the URL and network."
        }
        AttemptFailure::Transport(_) => "Could not reach the provider. Check the URL and network.",
        AttemptFailure::Definitive(_) => "The provider rejected the request. Please try again.",
    }
}
