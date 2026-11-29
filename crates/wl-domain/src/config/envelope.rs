//! Secret envelope: prefix-only classification and redacted display.
//!
//! Contract (A6 E1–E2): an envelope is classified ONLY by its literal prefix
//! (`dpapi:` / `base64:` / unknown). Unknown-format entries are preserved
//! byte-identical and never re-encoded or dropped.

use std::fmt;

pub const DPAPI_PREFIX: &str = "dpapi:";
pub const BASE64_PREFIX: &str = "base64:";

/// Envelope format as determined by the literal prefix alone (A6 E1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeKind {
    Dpapi,
    Base64,
    Unknown,
}

impl EnvelopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EnvelopeKind::Dpapi => "dpapi",
            EnvelopeKind::Base64 => "base64",
            EnvelopeKind::Unknown => "unknown",
        }
    }
}

impl fmt::Display for EnvelopeKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A stored secret envelope. The raw string is kept verbatim for byte-exact
/// write-back; `Debug`/`Display` expose only kind and payload length so no
/// key material can reach logs (A3 §3, A6 E7).
#[derive(Clone, PartialEq, Eq)]
pub struct SecretEnvelope(String);

impl SecretEnvelope {
    pub fn new(raw: String) -> Self {
        Self(raw)
    }

    /// Raw bytes exactly as stored — the only way to read the payload.
    pub fn raw(&self) -> &str {
        &self.0
    }

    /// Classification by literal prefix only (A6 E1).
    pub fn kind(&self) -> EnvelopeKind {
        if self.0.starts_with(DPAPI_PREFIX) {
            EnvelopeKind::Dpapi
        } else if self.0.starts_with(BASE64_PREFIX) {
            EnvelopeKind::Base64
        } else {
            EnvelopeKind::Unknown
        }
    }

    /// Bytes after the prefix; `None` for unknown-format entries.
    pub fn payload(&self) -> Option<&str> {
        self.0
            .strip_prefix(DPAPI_PREFIX)
            .or_else(|| self.0.strip_prefix(BASE64_PREFIX))
    }

    /// Reported length: payload bytes for classified envelopes, whole length
    /// for unknown formats (never the payload itself).
    pub fn payload_len(&self) -> usize {
        self.payload().map_or_else(|| self.0.len(), str::len)
    }
}

impl fmt::Display for SecretEnvelope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = self.kind();
        let length = self.payload_len();
        write!(formatter, "{kind}:[REDACTED len={length}]")
    }
}

impl fmt::Debug for SecretEnvelope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}
