//! Provider preset registry and pure M1–M12 config migration — Python
//! `providers.py` parity (plan §1.4 / A3 §6.3).
//!
//! WHY: the settings dialog and the recording pipeline need ONE
//! authoritative description of the eight cloud presets (plus the Custom
//! sentinel) with zero I/O, UI toolkit, or transport code. Every function
//! here is deterministic and NEVER raises on malformed input — config
//! handling degrades, never aborts startup.
//!
//! [`normalize_config`] rewrites only the five managed provider keys
//! {`provider`, `provider_variant`, `provider_base_url`, `model`,
//! `transcription_model`}, deletes nothing, never touches `api_key` fields
//! (M12), and is idempotent. M13–M23 continue in
//! [`crate::config::managed::normalize_dictation_keys`] immediately after
//! this call (Python `providers.normalize_config` → `_normalize_dictation_keys`
//! order); the raw document bytes stay untouched — normalization is
//! view-only.

use serde_json::{Map, Value};

use crate::config::managed::{resolve_provider_id, CUSTOM_PROVIDER_ID, KNOWN_PROVIDER_IDS};

pub const MODE_SINGLE: &str = "single";
pub const MODE_SPLIT: &str = "split";

// Wire-dialect tags (plan R5): plain literals matching the Python copies in
// `providers.py`/`llm_payloads.py` (no cross-imports; QA pins both equal).
pub const DIALECT_OPENAI: &str = "openai";
pub const DIALECT_MIMO_ASR: &str = "mimo-asr";

/// One selectable endpoint of a preset (only Xiaomi MiMo has four).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointVariant {
    /// Stored in config `provider_variant`.
    pub id: &'static str,
    /// Approved UI copy (A5A7 §1).
    pub label: &'static str,
    /// https, no trailing slash/query/userinfo/fragment (H4-safe).
    pub base_url: &'static str,
    /// Static key-format hint ("tp-xxxxx"); never a secret, never persisted.
    pub key_hint: &'static str,
}

/// One provider preset row of the registry (plan §1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderPreset {
    /// Stored in config `provider`.
    pub id: &'static str,
    /// Approved UI display label (plan §1.4).
    pub label: &'static str,
    /// Default endpoint (`""` for Custom).
    pub base_url: &'static str,
    /// `()` when the preset has one fixed URL.
    pub variants: &'static [EndpointVariant],
    /// `""` iff `variants` is empty; else a member of `variants`.
    pub default_variant_id: &'static str,
    /// [`DIALECT_OPENAI`] | [`DIALECT_MIMO_ASR`] (plan R5).
    pub dialect: &'static str,
    /// [`MODE_SINGLE`] | [`MODE_SPLIT`].
    pub model_field_mode: &'static str,
    /// Curated stage-1 suggestions (MiMo only).
    pub transcription_models: &'static [&'static str],
    /// Curated stage-2/single suggestions (MiMo only).
    pub post_process_models: &'static [&'static str],
    /// `""` unless curated (MiMo: `mimo-v2.6-flash`).
    pub default_model: &'static str,
    /// `""` unless split-curated (MiMo: `mimo-v2.5-asr`).
    pub default_transcription_model: &'static str,
    /// UI hint ONLY; the runtime key stays optional (D2).
    pub api_key_required: bool,
    /// Static hint text; never derived from a real key.
    pub api_key_hint: &'static str,
}

/// Single-URL, single-model preset row — six of the eight share this shape
/// (Python `_single`).
const fn single(
    id: &'static str,
    label: &'static str,
    url: &'static str,
    key_required: bool,
    hint: &'static str,
) -> ProviderPreset {
    ProviderPreset {
        id,
        label,
        base_url: url,
        variants: &[],
        default_variant_id: "",
        dialect: DIALECT_OPENAI,
        model_field_mode: MODE_SINGLE,
        transcription_models: &[],
        post_process_models: &[],
        default_model: "",
        default_transcription_model: "",
        api_key_required: key_required,
        api_key_hint: hint,
    }
}

/// Custom sentinel: a registry row for the UI, but [`get_provider`] returns
/// `None` for it — Custom has no preset endpoint (URL is user-owned), key
/// optional (D2).
const CUSTOM_PRESET: ProviderPreset = single(
    CUSTOM_PROVIDER_ID,
    "Custom (OpenAI-compatible URL)",
    "",
    false,
    "",
);

/// The four Xiaomi MiMo endpoint variants (the only preset with any).
static MIMO_VARIANTS: [EndpointVariant; 4] = [
    EndpointVariant {
        id: "api",
        label: "API (Pay-as-you-go)",
        base_url: "https://api.xiaomimimo.com/v1",
        key_hint: "",
    },
    EndpointVariant {
        id: "token-plan-ams",
        label: "Token Plan — Europe (AMS)",
        base_url: "https://token-plan-ams.xiaomimimo.com/v1",
        key_hint: "tp-xxxxx",
    },
    EndpointVariant {
        id: "token-plan-sgp",
        label: "Token Plan — Singapore (SGP)",
        base_url: "https://token-plan-sgp.xiaomimimo.com/v1",
        key_hint: "tp-xxxxx",
    },
    EndpointVariant {
        id: "token-plan-cn",
        label: "Token Plan — China (CN)",
        base_url: "https://token-plan-cn.xiaomimimo.com/v1",
        key_hint: "tp-xxxxx",
    },
];

/// THE registry — ids, labels, and URLs exactly per plan §1.4 (ruling R7,
/// verified 2026-11-16); insertion order == UI order, the Custom sentinel is
/// NOT a row (Python `_PRESETS`).
static PRESETS: [ProviderPreset; 8] = [
    ProviderPreset {
        id: "xiaomi-mimo",
        label: "Xiaomi MiMo",
        base_url: "https://api.xiaomimimo.com/v1",
        variants: &MIMO_VARIANTS,
        default_variant_id: "api",
        dialect: DIALECT_MIMO_ASR,
        model_field_mode: MODE_SPLIT,
        // TTS trio deliberately excluded (D2).
        transcription_models: &["mimo-v2.5-asr"],
        post_process_models: &["mimo-v2.6-flash", "mimo-v2.6-pro"],
        default_model: "mimo-v2.6-flash",
        default_transcription_model: "mimo-v2.5-asr",
        api_key_required: true,
        api_key_hint: "Token Plan keys look like tp-xxxxx; use the cluster URL matching your plan.",
    },
    single("openai", "OpenAI", "https://api.openai.com/v1", true, ""),
    single(
        "google-gemini",
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        true,
        "",
    ),
    // A6 canonical base — https://api.deepseek.com (…/v1 is an alias);
    // plan §1.4 corrected by ruling R-2.
    single("deepseek", "DeepSeek", "https://api.deepseek.com", true, ""),
    single("groq", "Groq", "https://api.groq.com/openai/v1", true, ""),
    single("mistral", "Mistral", "https://api.mistral.ai/v1", true, ""),
    single(
        "openrouter",
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        true,
        "",
    ),
    single(
        "ollama-local",
        "Ollama (local)",
        "http://localhost:11434/v1",
        false,
        "Local server: the API key is ignored and may be left empty.",
    ),
];

/// The eight presets in UI order; the Custom sentinel is excluded (Python
/// `list_providers`).
pub fn list_providers() -> &'static [ProviderPreset] {
    &PRESETS
}

/// True for any preset id or the `custom` sentinel — Python
/// `providers.is_known_provider` (trimmed match, `false` for anything else).
pub fn is_known_provider(provider_id: &str) -> bool {
    KNOWN_PROVIDER_IDS.contains(&provider_id.trim())
}

/// Display label → preset id; unknown label → `None` (Python
/// `providers.provider_id_from_display` — NEVER guess an id).
///
/// The lookup is the registry's exact trimmed label match over the eight
/// presets plus the Custom sentinel, so it can only ever return an id the
/// registry itself owns.
pub fn provider_id_from_display(name: &str) -> Option<&'static str> {
    let wanted = name.trim();
    let preset = list_providers()
        .iter()
        .chain(std::iter::once(custom_preset()))
        .find(|preset| preset.label == wanted);
    preset.map(|preset| preset.id)
}

/// The preset for an id; strings are trimmed, `None` for Custom/unknown
/// (Python `get_provider`).
pub fn get_provider(provider_id: &str) -> Option<&'static ProviderPreset> {
    let wanted = provider_id.trim();
    PRESETS.iter().find(|preset| preset.id == wanted)
}

/// Custom sentinel row — UI copy only; `get_provider` still returns `None`
/// for `custom` (Python `_CUSTOM`).
pub fn custom_preset() -> &'static ProviderPreset {
    &CUSTOM_PRESET
}

/// Stripped string for any input; non-strings become `""` (never raises).
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(raw)) => raw.trim().to_owned(),
        _ => String::new(),
    }
}

/// Rules M5/M6: a valid variant id/label maps to itself; an invalid, blank,
/// or non-string value maps to the preset default; a preset without variants
/// yields `""` (never a dangling id).
fn resolve_variant_id(preset: &ProviderPreset, candidate: &str) -> String {
    if preset.variants.is_empty() {
        return String::new();
    }
    for variant in preset.variants {
        if candidate == variant.id || candidate == variant.label {
            return variant.id.to_owned();
        }
    }
    preset.default_variant_id.to_owned()
}

/// Rule M7: a known preset resolves to its registry endpoint for the
/// resolved variant (stored value ignored — registry wins); a preset without
/// variants resolves to its single `base_url`.
fn resolve_base_url(preset: &ProviderPreset, candidate: &str) -> String {
    if preset.variants.is_empty() {
        return preset.base_url.to_owned();
    }
    let wanted = resolve_variant_id(preset, candidate);
    preset
        .variants
        .iter()
        .find(|variant| variant.id == wanted)
        .map_or_else(
            || preset.base_url.to_owned(),
            |variant| variant.base_url.to_owned(),
        )
}

/// M1–M12 migration applied to the typed view IN PLACE (Python
/// `providers.normalize_config`): managed provider keys only, nothing
/// deleted, `api_key` fields never touched (M12), idempotent, never raises.
/// M13–M23 run separately in
/// [`crate::config::managed::normalize_dictation_keys`] right after this.
pub fn normalize_config(view: &mut Map<String, Value>) {
    // M1/M2/M3: absent | non-str | blank | unknown id -> "custom".
    let provider = resolve_provider_id(view.get("provider"));
    view.insert("provider".to_owned(), Value::String(provider.clone()));
    match get_provider(&provider) {
        // M4: Custom touches nothing else — URL/model stay byte-identical;
        // only the two managed strays are cleared (R3 IFF).
        None => {
            view.insert("provider_variant".to_owned(), Value::String(String::new()));
            view.insert(
                "transcription_model".to_owned(),
                Value::String(String::new()),
            );
        }
        Some(preset) => {
            // M5/M6: variant -> valid id, preset default, or "".
            let variant = resolve_variant_id(preset, &text(view.get("provider_variant")));
            view.insert(
                "provider_variant".to_owned(),
                Value::String(variant.clone()),
            );
            // M7: the registry endpoint wins; the stored file value is
            // discarded.
            let base_url = resolve_base_url(preset, &variant);
            view.insert("provider_base_url".to_owned(), Value::String(base_url));
            if preset.model_field_mode == MODE_SPLIT {
                // M8/M9: split presets always store both curated stage models.
                if text(view.get("model")).is_empty() {
                    view.insert(
                        "model".to_owned(),
                        Value::String(preset.default_model.to_owned()),
                    );
                }
                if text(view.get("transcription_model")).is_empty() {
                    view.insert(
                        "transcription_model".to_owned(),
                        Value::String(preset.default_transcription_model.to_owned()),
                    );
                }
            } else {
                // M10 fail-closed "" / M11: no stage-1 value leaks across
                // vendors (R3 IFF at load).
                if text(view.get("model")).is_empty() {
                    view.insert("model".to_owned(), Value::String(String::new()));
                }
                view.insert(
                    "transcription_model".to_owned(),
                    Value::String(String::new()),
                );
            }
        }
    }
}
