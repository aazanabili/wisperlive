//! Managed keys: `DEFAULT_CONFIG`, M13–M23 coercion, and the K1–K8 secret-map
//! helpers as PURE functions (Python `dictation_config.py` parity: never
//! raises, idempotent, unknown keys untouched).
//!
//! M1–M12 provider-preset normalization runs in
//! [`crate::providers::normalize_config`] on the typed view prior to
//! `normalize_dictation_keys`, while `ConfigDocument` keeps the raw stored
//! bytes verbatim.

use serde_json::{Map, Value};

use crate::config::document::{
    ConfigDocument, API_KEYS_PROTECTED, API_KEY_PLAINTEXT, API_KEY_PROTECTED_LEGACY,
};
use crate::config::envelope::BASE64_PREFIX;
use crate::secrets::SecretString;

pub const CUSTOM_PROVIDER_ID: &str = "custom";

/// M16/K2/K3 id set — the ids Python passes as `preset_ids`/`_KNOWN`
/// (`providers.py`). The full preset registry and M1–M12 normalization live
/// in [`crate::providers`].
pub const KNOWN_PROVIDER_IDS: [&str; 9] = [
    "xiaomi-mimo",
    "openai",
    "google-gemini",
    "deepseek",
    "groq",
    "mistral",
    "openrouter",
    "ollama-local",
    CUSTOM_PROVIDER_ID,
];

const MODES: [&str; 3] = ["local", "chunked", "live"];
const CLEANUP: [&str; 3] = ["cloud", "local-ollama", "off"];
const SIZES: [&str; 3] = ["auto", "fast", "standard"];
const LIVE_ENGINES: [&str; 3] = ["local", "gemini-live", "openai-realtime"];
const POLISH: [&str; 2] = ["insert", "replace-experimental"];
const MODEL_STATES: [&str; 3] = ["absent", "ready", "stale"];
const GROQ_WHISPER_ENGINE: &str = "groq-whisper";
const STRING_SETTINGS: [&str; 3] = ["chunked_asr_model", "cleanup_model", "model_store_dir"];
const LITERAL_TRUE_FLAGS: [&str; 3] = [
    "gemini_consent",
    "gemini_paid_key_confirmed",
    "first_run_guidance_seen",
];

/// Managed-key inventory in exact Python `DEFAULT_CONFIG` order — also the
/// write order for managed keys (A3 §5.4). `api_key` is managed for reads but
/// is removed from every write.
pub const MANAGED_KEYS: [&str; 29] = [
    API_KEY_PLAINTEXT,
    "provider",
    "provider_variant",
    "provider_base_url",
    "model",
    "transcription_model",
    "target_language",
    "shortcut",
    "mode",
    "minimize_to_tray",
    "start_minimized",
    "run_at_startup",
    "theme",
    "installed_release_tag",
    "dictation_mode",
    "cleanup_mode",
    "model_size",
    "chunked_engine",
    "chunked_asr_model",
    "live_engine",
    "polish_mode",
    "gemini_consent",
    "gemini_paid_key_confirmed",
    "cleanup_model",
    "model_store_dir",
    "local_models",
    API_KEYS_PROTECTED,
    "first_run_guidance_seen",
    "quota_limits",
];

pub fn is_managed(key: &str) -> bool {
    MANAGED_KEYS.contains(&key)
}

/// `DEFAULT_CONFIG` with fresh containers per call — Python's
/// `_fresh_defaults` (a shared `copy()` is shallow: A3 s1.1 hazard).
pub fn default_config() -> Map<String, Value> {
    let defaults: [(&str, Value); 29] = [
        (API_KEY_PLAINTEXT, Value::String(String::new())),
        ("provider", Value::String(CUSTOM_PROVIDER_ID.to_owned())),
        ("provider_variant", Value::String(String::new())),
        ("provider_base_url", Value::String(String::new())),
        ("model", Value::String(String::new())),
        ("transcription_model", Value::String(String::new())),
        ("target_language", Value::String("English".to_owned())),
        ("shortcut", Value::String("ctrl+space".to_owned())),
        ("mode", Value::String("toggle".to_owned())),
        ("minimize_to_tray", Value::Bool(true)),
        ("start_minimized", Value::Bool(false)),
        ("run_at_startup", Value::Bool(false)),
        ("theme", Value::String("dark".to_owned())),
        ("installed_release_tag", Value::String(String::new())),
        ("dictation_mode", Value::String("local".to_owned())),
        ("cleanup_mode", Value::String("cloud".to_owned())),
        ("model_size", Value::String("auto".to_owned())),
        ("chunked_engine", Value::String(String::new())),
        ("chunked_asr_model", Value::String(String::new())),
        ("live_engine", Value::String("local".to_owned())),
        ("polish_mode", Value::String("insert".to_owned())),
        ("gemini_consent", Value::Bool(false)),
        ("gemini_paid_key_confirmed", Value::Bool(false)),
        ("cleanup_model", Value::String(String::new())),
        ("model_store_dir", Value::String(String::new())),
        ("local_models", Value::Object(Map::new())),
        (API_KEYS_PROTECTED, Value::Object(Map::new())),
        ("first_run_guidance_seen", Value::Bool(false)),
        ("quota_limits", Value::Object(Map::new())),
    ];
    defaults
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// Typed view: fresh defaults merged with the document's managed values
/// (document wins where present). Unknown keys live only in the document so
/// they round-trip without entering the write of managed keys (A3 §3/§5.4).
pub fn view_from_document(document: &ConfigDocument) -> Map<String, Value> {
    let mut view = default_config();
    for key in MANAGED_KEYS {
        if let Some(value) = document.get(key) {
            view.insert(key.to_owned(), value.clone());
        }
    }
    view
}

/// D-5 fail-closed accessors: type-invalid stored values read as the default
/// in memory while the document keeps them verbatim for round-trip.
pub fn view_str<'a>(view: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    match view.get(key) {
        Some(Value::String(text)) => text.as_str(),
        _ => default,
    }
}

pub fn view_bool(view: &Map<String, Value>, key: &str, default: bool) -> bool {
    match view.get(key) {
        Some(Value::Bool(flag)) => *flag,
        _ => default,
    }
}

/// M13/M14/M15/M18 core: absent/non-str/blank/unknown → `default`; a valid
/// value passes trimmed (canonical values never carry spaces).
fn choice(value: Option<&Value>, default: &str, options: &[&str]) -> String {
    if let Some(Value::String(text)) = value {
        let trimmed = text.trim();
        if options.contains(&trimmed) {
            return trimmed.to_owned();
        }
    }
    default.to_owned()
}

/// M13–M23 (+K1) applied to the typed view in place: pure, idempotent, never
/// raises, unknown keys untouched (they live in the document); M1–M12
/// provider normalization runs in [`crate::providers::normalize_config`]
/// immediately before this function while raw document bytes stay verbatim.
pub fn normalize_dictation_keys(view: &mut Map<String, Value>) {
    // M13/M14/M15/M18: mode/size/engine enums fail closed to their defaults.
    for (key, default, options) in [
        ("dictation_mode", "local", MODES.as_slice()),
        ("cleanup_mode", "cloud", CLEANUP.as_slice()),
        ("model_size", "auto", SIZES.as_slice()),
        ("live_engine", "local", LIVE_ENGINES.as_slice()),
    ] {
        let normalized = choice(view.get(key), default, options);
        view.insert(key.to_owned(), Value::String(normalized));
    }

    // M16: "" (inherit provider) and "groq-whisper" plus the injected id set
    // pass trimmed; anything else fails closed to "" (never rewritten to a
    // preset id by us — A3 s1.2).
    let engine = match view.get("chunked_engine") {
        Some(Value::String(text)) => text.trim().to_owned(),
        _ => String::new(),
    };
    let engine_valid = engine.is_empty()
        || engine == GROQ_WHISPER_ENGINE
        || KNOWN_PROVIDER_IDS.contains(&engine.as_str());
    let engine = if engine_valid { engine } else { String::new() };
    view.insert("chunked_engine".to_owned(), Value::String(engine));

    // M17: non-string fails closed to ""; valid strings pass AS-IS (no strip).
    for key in STRING_SETTINGS {
        if !matches!(view.get(key), Some(Value::String(_))) {
            view.insert(key.to_owned(), Value::String(String::new()));
        }
    }

    // M19: EXACT values only — " insert " with spaces is not valid (U3).
    let polish = match view.get("polish_mode") {
        Some(Value::String(text)) if POLISH.contains(&text.as_str()) => text.clone(),
        _ => "insert".to_owned(),
    };
    view.insert("polish_mode".to_owned(), Value::String(polish));

    // M20/M22: literal JSON `true` only — "yes"/1/"true" all become false.
    for key in LITERAL_TRUE_FLAGS {
        let literal = matches!(view.get(key), Some(Value::Bool(true)));
        view.insert(key.to_owned(), Value::Bool(literal));
    }

    // M21: readiness cache — non-map → {}; only known-state string entries
    // survive (crash residue such as "downloading" drops); unknown ids live.
    let models = match view.get("local_models") {
        Some(Value::Object(map)) => Value::Object(
            map.iter()
                .filter(|(_, entry)| match entry {
                    Value::String(state) => MODEL_STATES.contains(&state.as_str()),
                    _ => false,
                })
                .map(|(key, entry)| (key.clone(), entry.clone()))
                .collect(),
        ),
        _ => Value::Object(Map::new()),
    };
    view.insert("local_models".to_owned(), models);

    // M23: quota overrides — only positive integers (`bool` is NOT an int);
    // under `arbitrary_precision`, `as_i64()` still parses exact base-10 signed
    // 64-bit integers only, rejecting `1.0`, `1e16`, and >i64::MAX literals.
    let limits = match view.get("quota_limits") {
        Some(Value::Object(map)) => Value::Object(
            map.iter()
                .filter(|(_, entry)| matches!(entry.as_i64(), Some(limit) if limit > 0))
                .map(|(key, entry)| (key.clone(), entry.clone()))
                .collect(),
        ),
        _ => Value::Object(Map::new()),
    };
    view.insert("quota_limits".to_owned(), limits);

    // K1: secret-map coercion — str → str envelope entries only.
    let coerced = coerce_key_map(view.get(API_KEYS_PROTECTED));
    view.insert(API_KEYS_PROTECTED.to_owned(), Value::Object(coerced));
}

/// K1: only `str → str` envelope entries survive; non-map becomes empty
/// (Python `coerce_key_map` — never raises).
pub fn coerce_key_map(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map
            .iter()
            .filter(|(_, entry)| entry.is_string())
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect(),
        _ => Map::new(),
    }
}

/// D9/D11 warning input: stored entries using the base64 fallback — a COUNT
/// ONLY, so the aggregated per-load notice can never leak key bytes.
pub fn base64_fallback_count(value: Option<&Value>) -> usize {
    coerce_key_map(value)
        .values()
        .filter(|entry| match entry {
            Value::String(raw) => raw.starts_with(BASE64_PREFIX),
            _ => false,
        })
        .count()
}

/// K2 (with K7's misattribution guard): legacy plaintext migrates ONLY into
/// an empty slot for the configured vendor — an existing slot always wins.
/// A protect failure returns the map unchanged: never a plaintext downgrade
/// (Python `migrate_legacy_key` parity, A6 E8).
pub fn migrate_legacy_key<E>(
    keys_map: Map<String, Value>,
    legacy: Option<&str>,
    vendor: &str,
    protect: impl FnOnce(&str) -> Result<String, E>,
) -> Map<String, Value> {
    let mut updated = coerce_key_map(Some(&Value::Object(keys_map)));
    let legacy = legacy.unwrap_or_default();
    if legacy.is_empty() || updated.contains_key(vendor) {
        return updated;
    }
    if let Ok(blob) = protect(legacy) {
        updated.insert(vendor.to_owned(), Value::String(blob));
    }
    updated
}

/// K3: the map is authoritative — `None` when the current vendor has NO slot
/// (the caller keeps its in-memory legacy value), `Some(Err(_))` when a slot
/// exists but fails to decrypt (typed error, never a silent `""`).
pub fn derive_current_key<E>(
    keys_map: &Map<String, Value>,
    vendor: &str,
    unprotect: impl FnOnce(&str) -> Result<SecretString, E>,
) -> Option<Result<SecretString, E>> {
    match keys_map.get(vendor) {
        Some(Value::String(entry)) => Some(unprotect(entry)),
        _ => None,
    }
}

/// K4 dual-write: the current vendor's slot takes the fresh blob; all other
/// vendors pass through byte-identical; `str → str` only (A6 §4.2).
pub fn disk_key_map(keys_map: Map<String, Value>, vendor: &str, blob: &str) -> Map<String, Value> {
    let mut updated = coerce_key_map(Some(&Value::Object(keys_map)));
    updated.insert(vendor.to_owned(), Value::String(blob.to_owned()));
    updated
}

/// K8: one-time rewrite flag — true only for a plaintext or pre-map file.
/// Phase 1 asserts this flag and performs NO write (binding C1).
pub fn needs_secret_rewrite(raw: &Map<String, Value>) -> bool {
    raw.contains_key(API_KEY_PLAINTEXT)
        && (!raw.contains_key(API_KEY_PROTECTED_LEGACY) || !raw.contains_key(API_KEYS_PROTECTED))
}

/// Vendor resolution for key-map operations (the K2/K3/K4 guard):
/// absent/non-str/blank/unknown → `custom` (Python `resolve_provider_id`).
/// DERIVED ONLY — the raw stored `provider` key in `ConfigDocument` is kept
/// verbatim while `crate::providers::normalize_config` normalizes the view.
pub fn resolve_provider_id(value: Option<&Value>) -> String {
    if let Some(Value::String(text)) = value {
        let trimmed = text.trim();
        if KNOWN_PROVIDER_IDS.contains(&trimmed) {
            return trimmed.to_owned();
        }
    }
    CUSTOM_PROVIDER_ID.to_owned()
}
