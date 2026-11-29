//! Fail-closed session preflight and least-privilege key extraction
//! (`dictation_session.preflight` / `_api_keys_for` parity).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use wl_domain::config::managed::{resolve_provider_id, view_bool, view_str};
use wl_domain::gemini_gate::{self, require_gemini_route};
use wl_domain::groq_wire::GROQ_ENGINE_ID;
use wl_domain::live::{live_model_id, LiveEngineKind};
use wl_domain::local_model::resolve_model_id;
use wl_domain::{resolve_chunked_engine, Map, Value};

use crate::ports::ProviderGatewayPort;
use crate::usecases::chunked_engine::OLLAMA_BASE_URL;
use crate::usecases::live_error::{GOOGLE_KEY_MESSAGE, OPENAI_KEY_MESSAGE};
use crate::usecases::local_engine::capability_probe;

use super::session_error::SessionPreflightError;

pub const DICTATION_MODES: [&str; 3] = ["local", "chunked", "live"];
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(2);

/// A3 s2.2 least-privilege key extraction from an already-decrypted key map.
pub fn least_privilege_keys(
    view: &Map<String, Value>,
    all_keys: &BTreeMap<String, String>,
    mode: &str,
    resolved: &str,
) -> BTreeMap<String, String> {
    let mut vendors = BTreeSet::new();
    vendors.insert(resolve_provider_id(view.get("provider")));
    if mode == "chunked" {
        vendors.insert(if resolved == GROQ_ENGINE_ID {
            "groq".to_owned()
        } else {
            resolved.to_owned()
        });
    }
    if mode == "live" && resolved != "local" {
        let slot = if resolved == "gemini-live" {
            "google-gemini"
        } else {
            "openai"
        };
        vendors.insert(slot.to_owned());
    }
    let mut filtered = BTreeMap::new();
    for vendor in vendors {
        if let Some(key) = all_keys.get(&vendor).filter(|v| !v.is_empty()) {
            filtered.insert(vendor, key.clone());
        }
    }
    filtered
}

/// Preflight guard order matching Python `dictation_session.preflight` verbatim.
pub fn preflight_session(
    view: &Map<String, Value>,
    all_keys: &BTreeMap<String, String>,
    has_local_backend: bool,
    has_ws_transport: bool,
    gateway: &dyn ProviderGatewayPort,
) -> Result<String, SessionPreflightError> {
    let mode = view_str(view, "dictation_mode", "local");
    let cleanup = view_str(view, "cleanup_mode", "cloud");
    if cleanup == "local-ollama"
        && gateway
            .probe_presence(OLLAMA_BASE_URL, OLLAMA_TIMEOUT)
            .is_err()
    {
        return Err(SessionPreflightError::OllamaUnreachable);
    }
    let gemini_enabled = view_bool(view, "gemini_consent", false)
        || view_bool(view, "gemini_paid_key_confirmed", false);
    let provider_id = resolve_provider_id(view.get("provider"));
    let base_url = view_str(view, "provider_base_url", "");

    if mode == "live" {
        return preflight_live(
            view,
            all_keys,
            gemini_enabled,
            has_local_backend,
            has_ws_transport,
        );
    }
    if mode == "local" {
        if cleanup == "cloud" {
            require_gemini_route(&provider_id, base_url, gemini_enabled)
                .map_err(|_| SessionPreflightError::ConsentRequired)?;
        }
        let (capable, _) = capability_probe();
        let model_id = resolve_model_id(view_str(view, "model_size", "auto"), capable);
        preflight_local_ready(view, has_local_backend, model_id)?;
        if cleanup == "cloud" {
            require_classic_stage(view)?;
        }
        return Ok("local".to_owned());
    }
    let resolved = resolve_chunked_engine(view);
    if resolved != GROQ_ENGINE_ID || cleanup == "cloud" {
        require_gemini_route(&provider_id, base_url, gemini_enabled)
            .map_err(|_| SessionPreflightError::ConsentRequired)?;
    }
    if resolved == GROQ_ENGINE_ID {
        if all_keys.get("groq").map_or(true, String::is_empty) {
            return Err(SessionPreflightError::MissingKey(
                "Add your Groq API key in Settings before recording.",
            ));
        }
    } else {
        if resolved == "custom" && resolved != provider_id {
            return Err(SessionPreflightError::InvalidCustomChunkedEngine);
        }
        if resolved == gemini_gate::GEMINI_PROVIDER_ID {
            require_gemini_route(gemini_gate::GEMINI_PROVIDER_ID, "", gemini_enabled)
                .map_err(|_| SessionPreflightError::ConsentRequired)?;
        }
        if cleanup != "off" {
            require_classic_stage(view)?;
        }
    }
    Ok(resolved)
}

fn preflight_live(
    view: &Map<String, Value>,
    all_keys: &BTreeMap<String, String>,
    gemini_enabled: bool,
    has_local_backend: bool,
    has_ws_transport: bool,
) -> Result<String, SessionPreflightError> {
    let raw_live = view_str(view, "live_engine", "local");
    let engine_id = if raw_live.is_empty() {
        "local"
    } else {
        raw_live
    };
    if engine_id == "local" {
        let (capable, _) = capability_probe();
        let model_id = live_model_id(view_str(view, "model_size", "auto"), capable);
        preflight_local_ready(view, has_local_backend, model_id)?;
        return Ok("local".to_owned());
    }
    let Some(kind) = LiveEngineKind::from_id(engine_id) else {
        return Err(SessionPreflightError::UnsupportedLiveEngine);
    };
    if kind == LiveEngineKind::GeminiLive {
        require_gemini_route(gemini_gate::GEMINI_PROVIDER_ID, "", gemini_enabled)
            .map_err(|_| SessionPreflightError::ConsentRequired)?;
    }
    if all_keys.get(kind.key_slot()).map_or(true, String::is_empty) {
        let msg = if kind == LiveEngineKind::GeminiLive {
            GOOGLE_KEY_MESSAGE
        } else {
            OPENAI_KEY_MESSAGE
        };
        return Err(SessionPreflightError::MissingKey(msg));
    }
    if !has_ws_transport {
        return Err(SessionPreflightError::TransportUnavailable);
    }
    Ok(engine_id.to_owned())
}

fn preflight_local_ready(
    view: &Map<String, Value>,
    has_local_backend: bool,
    model_id: &str,
) -> Result<(), SessionPreflightError> {
    if !has_local_backend {
        return Err(SessionPreflightError::LocalBackendUnavailable);
    }
    let ready = view
        .get("local_models")
        .and_then(Value::as_object)
        .and_then(|map| map.get(model_id))
        .and_then(Value::as_str)
        == Some("ready");
    if !ready {
        return Err(SessionPreflightError::ModelNotDownloaded {
            model_id: model_id.to_owned(),
        });
    }
    Ok(())
}

fn require_classic_stage(view: &Map<String, Value>) -> Result<(), SessionPreflightError> {
    let url_ok = !view_str(view, "provider_base_url", "").trim().is_empty();
    let post_ok = !view_str(view, "model", "").trim().is_empty();
    let trans_raw = view_str(view, "transcription_model", "").trim();
    let trans_ok = !trans_raw.is_empty() || post_ok;
    if !(url_ok && trans_ok && post_ok) {
        return Err(SessionPreflightError::MissingProviderConfig);
    }
    Ok(())
}
