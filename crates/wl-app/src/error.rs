//! Typed error taxonomy for the application layer (A6 §4.3, A3 §9).
//! Every `Display`/`Debug` is redacted by construction: vendor ids, counts,
//! paths, and OS messages only — never envelope payloads or key bytes.

use thiserror::Error;

/// Store-level failures surfaced by `wl-infra-config`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StoreError {
    #[error("configuration store i/o failed: {0}")]
    Io(String),
    #[error("production configuration path is read-only in this phase; write refused")]
    ProductionWriteForbidden,
    #[error("production configuration directory could not be resolved; write refused")]
    DirectoryUnavailable,
}

/// Protection must never downgrade (A6 E5): failure is always an error, and
/// the caller aborts before any file is written.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtectError {
    #[error("secret protection is unavailable on this machine")]
    Unavailable,
}

/// Fail-closed decrypt taxonomy (A6 §4.3): the envelope bytes stay in the
/// document; only this typed error escapes, never a silent `""` (D-1).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UnprotectError {
    #[error("secret envelope uses an unsupported format")]
    UnsupportedEnvelope,
    #[error("secret envelope could not be decrypted")]
    DecryptFailed,
    #[error("secret envelope encoding is invalid")]
    InvalidEncoding,
}

/// Save failure taxonomy (A6 §4.3). `ProtectUnavailable` is returned before
/// any temp file exists so a failed protect can never produce a partial or
/// downgraded write (A6 E5/E8).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SaveError {
    #[error("i/o failure while writing the configuration: {0}")]
    Io(String),
    #[error("production configuration path is read-only in this phase; save refused")]
    ProductionWriteForbidden,
    #[error("secret protection failed; save aborted before any file was written")]
    ProtectUnavailable,
    #[error("configuration serialization failed: {0}")]
    Serialize(String),
}

/// Injection / paste failure surface (plan rust-rewrite-phase18-injection).
///
/// Every `Display` is the VERBATIM user-safe Python `PasteError` message
/// (`auto_typer.py`) — safe to show in the UI, free of clipboard content,
/// typed text, and OS error strings. Variants are payload-free on purpose:
/// the one non-user-facing adapter verdict ([`crate::ports::CopyError`])
/// collapses into [`InjectionError::ClipboardBusy`] at the policy seam, and
/// half-sent/unsupported/unavailable failures stay distinguishable for the
/// caller without ever carrying a transcript.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum InjectionError {
    /// A `SendInput` chunk was only partially accepted (UIPI or a rejected
    /// event): a half-sent injection must surface, never pretend success.
    #[error("Could not inject keystrokes into the active window.")]
    PartialInject,
    /// `_copy_with_retry` exhausted its bounded retry BEFORE any keystroke,
    /// so stale clipboard content is never pasted.
    #[error("The clipboard is busy. Please try again.")]
    ClipboardBusy,
    /// The platform paste keystroke could not be sent (also the wrap for
    /// `linux_hotkey.HotkeyError` / missing X11 display, Python parity).
    #[error("Could not send the paste keystroke to the active window.")]
    PasteKeyFailed,
    /// `tap_shift_left` on a non-Windows sink: select-back is Windows-only;
    /// the caller falls back to insert (A6 s4.2, Linux polish stays
    /// insert-only).
    #[error("Select-back replace is available on Windows only; using insert instead.")]
    SelectBackUnsupported,
    /// This host has no working injection path (adapter stub on a platform
    /// without the stack) — honest unavailability, never a silent no-op
    /// pretending to type.
    #[error("keystroke injection is unavailable on this machine")]
    Unavailable,
}

/// The focus guard's single verdict (focus_guard.py `FocusLostError`).
///
/// `Display` is VERBATIM Python (L156-158): user-safe by construction — it
/// names no window title, no process, and no clipboard/phrase content, and
/// promises the emission was retained (the actor slice re-aims; nothing is
/// lost).
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[error(
    "Typing moved to another window. Re-focus the original window to continue; nothing was lost."
)]
pub struct FocusLostError;

impl From<StoreError> for SaveError {
    fn from(value: StoreError) -> Self {
        match value {
            StoreError::Io(message) => SaveError::Io(message),
            StoreError::ProductionWriteForbidden | StoreError::DirectoryUnavailable => {
                SaveError::ProductionWriteForbidden
            }
        }
    }
}
