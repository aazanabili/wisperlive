//! Secret hygiene types: zeroize-on-drop plaintext and redacted-by-construction
//! formatting so key material can never reach logs, notices, or error strings
//! (A6 E7, A3 §3).

use std::fmt;

use zeroize::Zeroizing;

/// Plaintext secret. The backing `String` is zeroized on drop; both `Debug`
/// and `Display` render `<redacted>` — reading the plaintext requires the
/// explicit `expose` call at a trust boundary (the protector seam).
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// Explicit opt-in plaintext read. Only secret-boundary code (protector
    /// adapters, save-path protection) may call this.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<redacted>")
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<redacted>")
    }
}

/// Provenance of the in-memory current key. It governs fail-closed saves
/// (A6 E4): `UserSet` materializes a fresh envelope; `DerivedFromEnvelope`
/// and `LegacyInMemory` preserve any envelope already stored in the
/// document; `DecryptFailed` keeps the stored bytes untouched (D-1).
///
/// The failed envelope's raw bytes are NOT duplicated here — `ConfigDocument`
/// is the single source of truth for anything written back (A3 §3), which
/// keeps exactly one copy that round-trips byte-identically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotOrigin {
    DerivedFromEnvelope,
    LegacyInMemory,
    UserSet,
    DecryptFailed,
}
