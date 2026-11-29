//! The secret protector seam (A3 §7.3): mirrors Python's injected
//! `protect`/`unprotect` callables. Domain and application code see only this
//! trait — DPAPI and base64 live behind it in `wl-infra-secrets`.

use wl_domain::{SecretEnvelope, SecretString};

use crate::error::{ProtectError, UnprotectError};

pub trait SecretProtectorPort {
    /// Never downgrades (A6 E5): on Windows a DPAPI failure returns
    /// `ProtectError::Unavailable` — there is no base64 fallback path.
    fn protect(&self, plaintext: &SecretString) -> Result<SecretEnvelope, ProtectError>;

    /// Fail-closed decrypt: typed errors, envelope bytes untouched (D-1).
    fn unprotect(&self, envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError>;
}
