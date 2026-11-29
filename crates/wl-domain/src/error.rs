//! Typed domain errors. Display/Debug text carries diagnostics only — never
//! document content, envelope payloads, or key bytes (A6 E7).

use std::fmt;

/// Malformed config input. The stored message comes from `serde_json` and
/// contains position/diagnostic text only; user-facing copy is composed by
/// the caller per A3 §9 ("path + defaults used, file left untouched").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigParseError {
    message: String,
}

impl ConfigParseError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ConfigParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = &self.message;
        write!(formatter, "config parse failed: {message}")
    }
}

impl std::error::Error for ConfigParseError {}

/// Serialization to the on-disk JSON shape failed (never leaks input bytes:
/// `serde_json` messages are position/diagnostic text only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializeError {
    message: String,
}

impl SerializeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SerializeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = &self.message;
        write!(formatter, "config serialization failed: {message}")
    }
}

impl std::error::Error for SerializeError {}
