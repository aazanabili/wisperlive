//! Secret protector adapter: the `SecretProtectorPort` implementation.
//!
//! * Windows: user-scoped DPAPI through hand-written `extern "system"` FFI —
//!   exact ABI mirror of `config_manager.py`, flags 0, null description, null
//!   entropy, `LocalFree` once (A6 E6, plan binding item 5). A protect
//!   failure is `ProtectUnavailable`; there is NO base64 downgrade on
//!   Windows (A6 E5).
//! * Non-Windows: `base64:` is the storage fallback (obfuscation only, D9
//!   count notice per load).
//! * Reading: `dpapi:` payloads decode on any platform but only DECRYPT on
//!   Windows; `base64:` reads everywhere (cross-platform file stability during
//!   the strangler period); unknown prefixes are `UnsupportedEnvelope`.

mod base64_obfuscation;
#[cfg(windows)]
mod dpapi;

use wl_app::{ProtectError, SecretProtectorPort, UnprotectError};
use wl_domain::{EnvelopeKind, SecretEnvelope, SecretString};

use crate::base64_obfuscation::{decode, encode};

/// Platform-appropriate protector (Windows DPAPI / non-Windows base64).
pub struct PlatformProtector;

impl SecretProtectorPort for PlatformProtector {
    fn protect(&self, plaintext: &SecretString) -> Result<SecretEnvelope, ProtectError> {
        protect_impl(plaintext)
    }

    fn unprotect(&self, envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
        match envelope.kind() {
            EnvelopeKind::Dpapi => decrypt_dpapi(envelope),
            EnvelopeKind::Base64 => decrypt_base64(envelope),
            EnvelopeKind::Unknown => Err(UnprotectError::UnsupportedEnvelope),
        }
    }
}

#[cfg(not(windows))]
fn protect_impl(plaintext: &SecretString) -> Result<SecretEnvelope, ProtectError> {
    // Non-Windows has no stdlib DPAPI: an opaque storage fallback only.
    Ok(SecretEnvelope::new(format!(
        "base64:{}",
        encode(plaintext.expose().as_bytes())
    )))
}

#[cfg(windows)]
fn protect_impl(plaintext: &SecretString) -> Result<SecretEnvelope, ProtectError> {
    // Never downgrade a Windows user's secret: failure fails the SAVE
    // (A6 E5 — parity with `_protect_api_key` raising `RuntimeError`).
    let blob =
        dpapi::protect(plaintext.expose().as_bytes()).map_err(|_| ProtectError::Unavailable)?;
    Ok(SecretEnvelope::new(format!("dpapi:{}", encode(&blob))))
}

fn decrypt_base64(envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
    let payload = envelope
        .payload()
        .ok_or(UnprotectError::UnsupportedEnvelope)?;
    let bytes = decode(payload)?;
    // Python decodes with `validate=True` then `.decode("utf-8")`; a Unicode
    // error is an undecryptable entry (fail-closed, envelope untouched).
    let plaintext = String::from_utf8(bytes).map_err(|_| UnprotectError::DecryptFailed)?;
    Ok(SecretString::new(plaintext))
}

#[cfg(windows)]
fn decrypt_dpapi(envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
    let payload = envelope
        .payload()
        .ok_or(UnprotectError::UnsupportedEnvelope)?;
    let blob = decode(payload)?;
    let bytes = dpapi::unprotect(&blob).map_err(|_| UnprotectError::DecryptFailed)?;
    let plaintext = String::from_utf8(bytes).map_err(|_| UnprotectError::DecryptFailed)?;
    Ok(SecretString::new(plaintext))
}

/// `dpapi:` on non-Windows decrypt-fails → unavailable, NEVER deleted
/// (A3 §7.1): the stored bytes stay in the document for the original machine.
#[cfg(not(windows))]
fn decrypt_dpapi(envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
    let payload = envelope
        .payload()
        .ok_or(UnprotectError::UnsupportedEnvelope)?;
    // Cross-platform contract: `dpapi:` payloads DECODE everywhere (so a
    // malformed blob is `InvalidEncoding` on every OS) but only DECRYPT on
    // Windows. A well-formed blob still fail-closes as `DecryptFailed`;
    // the envelope is never mutated (A3 §7.1).
    let _blob = decode(payload)?;
    Err(UnprotectError::DecryptFailed)
}
