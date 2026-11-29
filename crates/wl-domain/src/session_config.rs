//! Immutable session configuration snapshot (`dictation_types.SessionConfig`
//! + `build_session_config` parity, D10/D11).
//!
//! Built once at recording start from normalized config view + decrypted
//! least-privilege keys; `Debug` redacts `api_keys` (D11).

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Map, Value};

use crate::config::managed::{resolve_provider_id, view_bool, view_str};
use crate::dictation::resolve_chunked_engine;
use crate::providers::{self, DIALECT_OPENAI, MODE_SPLIT};

/// Immutable session snapshot consumed by workers/engines (D10/D11).
#[derive(Clone, PartialEq, Eq)]
pub struct SessionConfig {
    pub session_id: String,
    pub started_at_epoch: i64,
    pub dictation_mode: String,
    pub cleanup_mode: String,
    pub model_size: String,
    pub model_store_dir: String,
    pub chunked_engine: String,
    pub chunked_asr_model: String,
    pub live_engine: String,
    pub polish_mode: String,
    pub provider_id: String,
    pub provider_variant: String,
    pub provider_base_url: String,
    pub dialect: String,
    pub transcription_model: String,
    pub post_model: String,
    pub cleanup_model: String,
    pub target_language: String,
    pub gemini_enabled: bool,
    pub api_keys: BTreeMap<String, String>,
    pub quota_limits: Map<String, Value>,
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionConfig")
            .field("session_id", &self.session_id)
            .field("started_at_epoch", &self.started_at_epoch)
            .field("dictation_mode", &self.dictation_mode)
            .field("cleanup_mode", &self.cleanup_mode)
            .field("model_size", &self.model_size)
            .field("model_store_dir", &self.model_store_dir)
            .field("chunked_engine", &self.chunked_engine)
            .field("chunked_asr_model", &self.chunked_asr_model)
            .field("live_engine", &self.live_engine)
            .field("polish_mode", &self.polish_mode)
            .field("provider_id", &self.provider_id)
            .field("provider_variant", &self.provider_variant)
            .field("provider_base_url", &self.provider_base_url)
            .field("dialect", &self.dialect)
            .field("transcription_model", &self.transcription_model)
            .field("post_model", &self.post_model)
            .field("cleanup_model", &self.cleanup_model)
            .field("target_language", &self.target_language)
            .field("gemini_enabled", &self.gemini_enabled)
            .field("api_keys", &"<redacted>")
            .field("quota_limits", &self.quota_limits)
            .finish()
    }
}

/// Resolve dialect tag for a preset id (`custom`/unknown -> `"openai"`).
pub fn dialect_for_preset(provider_id: &str) -> &'static str {
    providers::get_provider(provider_id).map_or(DIALECT_OPENAI, |preset| preset.dialect)
}

/// Effective stage-1 transcription model (`providers.resolve_transcription_model` parity).
pub fn resolve_transcription_model(
    provider_id: &str,
    transcription_model: &str,
    model: &str,
) -> String {
    if let Some(preset) = providers::get_provider(provider_id) {
        if preset.model_field_mode == MODE_SPLIT {
            let stored = transcription_model.trim();
            let chosen = if stored.is_empty() {
                preset.default_transcription_model
            } else {
                stored
            };
            if !chosen.is_empty() {
                return chosen.to_owned();
            }
        }
    }
    model.trim().to_owned()
}

/// Build an immutable session snapshot (`dictation_types.build_session_config` parity).
pub fn build_session_config(
    view: &Map<String, Value>,
    session_id: impl Into<String>,
    started_at_epoch: i64,
    api_keys: BTreeMap<String, String>,
) -> SessionConfig {
    let provider_id = resolve_provider_id(view.get("provider"));
    let preset = providers::get_provider(&provider_id);
    let raw_variant = view_str(view, "provider_variant", "").trim();
    let (provider_variant, provider_base_url) = match preset {
        None => (
            String::new(),
            view_str(view, "provider_base_url", "").to_owned(),
        ),
        Some(preset) if preset.variants.is_empty() => (String::new(), preset.base_url.to_owned()),
        Some(preset) => {
            let found = preset
                .variants
                .iter()
                .find(|v| raw_variant == v.id || raw_variant == v.label);
            match found {
                Some(variant) => (variant.id.to_owned(), variant.base_url.to_owned()),
                None => {
                    let def = preset
                        .variants
                        .iter()
                        .find(|v| v.id == preset.default_variant_id);
                    (
                        preset.default_variant_id.to_owned(),
                        def.map_or(preset.base_url, |v| v.base_url).to_owned(),
                    )
                }
            }
        }
    };

    let raw_model = view_str(view, "model", "");
    let raw_transcription = view_str(view, "transcription_model", "");
    let quota_limits = match view.get("quota_limits") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let dictation_mode = non_empty_or(view_str(view, "dictation_mode", ""), "local");
    let model_size = non_empty_or(view_str(view, "model_size", ""), "auto");
    let live_engine = non_empty_or(view_str(view, "live_engine", ""), "local");
    let cleanup_mode = non_empty_or(view_str(view, "cleanup_mode", ""), "cloud");
    let polish_mode = non_empty_or(view_str(view, "polish_mode", ""), "insert");
    let gemini_enabled = view_bool(view, "gemini_consent", false)
        || view_bool(view, "gemini_paid_key_confirmed", false);

    SessionConfig {
        session_id: session_id.into(),
        started_at_epoch,
        dictation_mode,
        cleanup_mode,
        model_size,
        model_store_dir: view_str(view, "model_store_dir", "").to_owned(),
        chunked_engine: resolve_chunked_engine(view),
        chunked_asr_model: view_str(view, "chunked_asr_model", "").to_owned(),
        live_engine,
        polish_mode,
        dialect: dialect_for_preset(&provider_id).to_owned(),
        transcription_model: resolve_transcription_model(
            &provider_id,
            raw_transcription,
            raw_model,
        ),
        post_model: raw_model.trim().to_owned(),
        cleanup_model: view_str(view, "cleanup_model", "").to_owned(),
        target_language: view_str(view, "target_language", "").to_owned(),
        provider_id,
        provider_variant,
        provider_base_url,
        gemini_enabled,
        api_keys,
        quota_limits,
    }
}

fn non_empty_or(raw: &str, default: &str) -> String {
    if raw.is_empty() {
        default.to_owned()
    } else {
        raw.to_owned()
    }
}
