//! Domain events surfaced through `NoticePort`.
//!
//! Payload-free by construction: vendor ids and aggregate counts only, never
//! envelope bytes, payloads, or plaintext (A6 E7, D11 — one aggregated
//! base64-fallback count per load, never key bytes).

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainEvent {
    /// The canonical file could not be read (I/O) — defaults used, untouched.
    ConfigReadFailed,
    /// Malformed JSON or invalid UTF-8 — defaults in memory, file untouched.
    ConfigParseFailed,
    /// Valid JSON but not an object — loaded as empty + defaults (A6 E10).
    ConfigNotAnObject,
    /// A stored envelope failed to decrypt; the app holds no key for this
    /// vendor and the stored bytes are preserved (E2/E3, D-1).
    SecretDecryptFailed { vendor: String },
    /// A stored entry uses an unknown envelope format — preserved verbatim,
    /// reported with the vendor id only (A6 E1).
    UnsupportedEnvelope { vendor: String },
    /// Stored `base64:` fallback entries this load — count only (D9/D11).
    Base64FallbackUsed { count: usize },
}
