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
use zeroize::Zeroizing;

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

/// HN-RS1-04: validate UTF-8 while the bytes live in a `Zeroizing` buffer —
/// the failure path (and the post-copy success path) drops ZEROED memory.
/// `mode()`-style byte-exactness is not needed here: only `DecryptFailed`
/// vs `SecretString` is observable.
fn secret_from_utf8(bytes: Vec<u8>) -> Result<SecretString, UnprotectError> {
    let bytes = Zeroizing::new(bytes);
    let text = std::str::from_utf8(bytes.as_ref()).map_err(|_| UnprotectError::DecryptFailed)?;
    Ok(SecretString::new(text.to_owned()))
}

fn decrypt_base64(envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
    let payload = envelope
        .payload()
        .ok_or(UnprotectError::UnsupportedEnvelope)?;
    // Python decodes with `validate=True` then `.decode("utf-8")`; a Unicode
    // error is an undecryptable entry (fail-closed, envelope untouched).
    secret_from_utf8(decode(payload)?)
}

#[cfg(windows)]
fn decrypt_dpapi(envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
    let payload = envelope
        .payload()
        .ok_or(UnprotectError::UnsupportedEnvelope)?;
    // Ciphertext envelope bytes (never plaintext) stay outside the wrapper.
    let blob = decode(payload)?;
    secret_from_utf8(dpapi::unprotect(&blob).map_err(|_| UnprotectError::DecryptFailed)?)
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
