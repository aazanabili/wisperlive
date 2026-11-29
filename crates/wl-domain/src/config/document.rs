//! `ConfigDocument`: the authoritative raw config container.
//!
//! It holds ALL keys verbatim — unknown keys and envelope strings round-trip
//! byte-identically (war-room objection 1; A3 §3 single source of truth).
//! `Debug` prints keys only: values may contain secret material (A6 E7).

use std::fmt;

use serde_json::{Map, Value};

use crate::config::envelope::SecretEnvelope;
use crate::config::ordering::serialize_json;
use crate::error::{ConfigParseError, SerializeError};

/// In-memory plaintext key — dropped from every disk write (Python M12).
pub const API_KEY_PLAINTEXT: &str = "api_key";
/// Per-vendor envelope map (D9/K1).
pub const API_KEYS_PROTECTED: &str = "api_keys_protected";
/// Legacy single-key envelope — written LAST (A3 §5.4).
pub const API_KEY_PROTECTED_LEGACY: &str = "api_key_protected";

/// Result of parsing a config file: an object becomes a document; any other
/// top level (array/scalar) loads as empty + notice (A6 E10).
pub enum ParsedConfig {
    Object(ConfigDocument),
    NonObject,
}

#[derive(Clone, PartialEq)]
pub struct ConfigDocument {
    map: Map<String, Value>,
}

impl ConfigDocument {
    /// Parse a UTF-8 config document. Errors carry position/diagnostic text
    /// only (A3 §9 — no document content in error strings).
    pub fn parse_json(input: &str) -> Result<ParsedConfig, ConfigParseError> {
        let value: Value = serde_json::from_str(input)
            .map_err(|error| ConfigParseError::new(error.to_string()))?;
        Ok(match value {
            Value::Object(map) => ParsedConfig::Object(Self { map }),
            _ => ParsedConfig::NonObject,
        })
    }

    pub fn empty() -> Self {
        Self { map: Map::new() }
    }

    pub fn from_map(map: Map<String, Value>) -> Self {
        Self { map }
    }

    pub fn raw(&self) -> &Map<String, Value> {
        &self.map
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.map.get(key)
    }

    /// First-seen-order iteration (preserve_order) over every stored key.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.map.iter()
    }

    /// Stored envelope for a key when the value is a string.
    pub fn envelope(&self, key: &str) -> Option<SecretEnvelope> {
        match self.map.get(key) {
            Some(Value::String(raw)) => Some(SecretEnvelope::new(raw.clone())),
            _ => None,
        }
    }

    /// Tri-state read of one stored secret slot: absent / wrong type /
    /// envelope. Consumers can report the state without touching raw values.
    pub fn stored_envelope(&self, key: &str) -> StoredEnvelope {
        match self.map.get(key) {
            None => StoredEnvelope::Absent,
            Some(Value::String(raw)) => StoredEnvelope::Present(SecretEnvelope::new(raw.clone())),
            Some(_) => StoredEnvelope::InvalidType,
        }
    }

    /// Every entry of a secret-slot map, e.g. `api_keys_protected`:
    /// `(vendor, state)` in stored order; a non-map value yields nothing.
    pub fn stored_envelope_map(&self, key: &str) -> Vec<(String, StoredEnvelope)> {
        match self.map.get(key) {
            Some(Value::Object(map)) => map
                .iter()
                .map(|(vendor, entry)| match entry {
                    Value::String(raw) => (
                        vendor.clone(),
                        StoredEnvelope::Present(SecretEnvelope::new(raw.clone())),
                    ),
                    _ => (vendor.clone(), StoredEnvelope::InvalidType),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Deep-redacted copy for `wl-config-tool dump`: every envelope-looking
    /// string and every value under a secret-bearing key is replaced by
    /// `kind:[REDACTED len=N]`; the `api_key` plaintext becomes
    /// `[REDACTED len=N]`. Payload bytes are never emitted (A6 E7, A3 §3).
    pub fn redacted(&self) -> ConfigDocument {
        let map = self
            .map
            .iter()
            .map(|(key, value)| (key.clone(), redact_value(key, value)))
            .collect();
        Self { map }
    }

    /// Redacted document serialized with the on-disk profile (used by
    /// `wl-config-tool dump` — payload-free JSON on stdout).
    pub fn redacted_json(&self) -> Result<String, SerializeError> {
        let redacted = self.redacted();
        serialize_json(&Value::Object(redacted.map))
    }
}

/// State of one stored secret slot (A6 E1 tri-state: distinguish
/// `missing` from `invalid` from `present`).
#[derive(Clone, PartialEq)]
pub enum StoredEnvelope {
    Absent,
    InvalidType,
    Present(SecretEnvelope),
}

impl fmt::Debug for StoredEnvelope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoredEnvelope::Absent => formatter.write_str("Absent"),
            StoredEnvelope::InvalidType => formatter.write_str("InvalidType"),
            StoredEnvelope::Present(envelope) => {
                write!(formatter, "Present({envelope})")
            }
        }
    }
}

/// `Debug` prints keys only: values may hold envelopes or plaintext keys.
impl fmt::Debug for ConfigDocument {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&String> = self.map.keys().collect();
        formatter
            .debug_struct("ConfigDocument")
            .field("keys", &keys)
            .finish()
    }
}

fn is_secret_key(key: &str) -> bool {
    matches!(
        key,
        API_KEY_PLAINTEXT | API_KEYS_PROTECTED | API_KEY_PROTECTED_LEGACY
    )
}

fn is_envelope_string(raw: &str) -> bool {
    raw.starts_with(crate::config::envelope::DPAPI_PREFIX)
        || raw.starts_with(crate::config::envelope::BASE64_PREFIX)
}

/// Redaction marker for one stored value under a secret-bearing key.
fn redact_secret_value(value: &Value) -> Value {
    match value {
        Value::String(raw) => {
            let marker = if is_envelope_string(raw) {
                SecretEnvelope::new(raw.clone()).to_string()
            } else {
                format!("[REDACTED len={}]", raw.len())
            };
            Value::String(marker)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, entry)| (key.clone(), redact_secret_value(entry)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_secret_value).collect()),
        other => other.clone(),
    }
}

fn redact_value(key: &str, value: &Value) -> Value {
    if is_secret_key(key) {
        return redact_secret_value(value);
    }
    match value {
        Value::String(raw) if is_envelope_string(raw) => {
            Value::String(SecretEnvelope::new(raw.clone()).to_string())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(child_key, entry)| (child_key.clone(), redact_value(child_key, entry)))
                .collect(),
        ),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| redact_value(key, item)).collect())
        }
        other => other.clone(),
    }
}
