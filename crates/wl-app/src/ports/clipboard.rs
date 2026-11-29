//! Clipboard port (plan rust-rewrite-phase18-injection, a5 §3) — the ONE
//! seam through which saved/typed text reaches the system clipboard.
//!
//! WHY a port: `paste_text` / `SessionClipboard` orchestrate copy-retry,
//! settle, send, and the equality-guarded restore without knowing whether
//! the bytes move through Win32 `SetClipboardData` or an `xclip` subprocess
//! (pyperclip parity). The two implementations live in the adapter crates.
//!
//! D11 / no-transcript logging by construction: neither method can carry a
//! log line, and [`ClipboardPort::read_safe`] is `Option<String>` on purpose —
//! unreadable is a STATE (`None`), never an error the caller must fight.

use thiserror::Error;

/// Why a single clipboard WRITE attempt failed (a5 §3 — the adapter's
/// verdict, never shown directly to the user: policy collapses every
/// [`CopyError`] into the one user-safe "clipboard is busy" surface
/// `auto_typer._copy_with_retry` raises).
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum CopyError {
    /// The clipboard is held open or rejected the data (transient — policy
    /// retries exactly `CLIPBOARD_RETRY_ATTEMPTS` times before surfacing).
    #[error("the clipboard rejected the write")]
    Busy,
    /// No clipboard mechanism exists on this host (missing `xclip`/`xsel`,
    /// non-Windows stub) — the same bounded-retry policy applies so the user
    /// sees ONE busy surface, never a platform lecture.
    #[error("no clipboard mechanism is available on this machine")]
    Unavailable,
}

/// Outbound clipboard surface (a5 §3).
pub trait ClipboardPort {
    /// `_read_clipboard_safe`: NEVER errors — `None` means "unreadable right
    /// now" and the paste proceeds WITHOUT a scheduled restore (auto_typer
    /// L52: proceed, degrade, never block). Never logs content: the value
    /// travels only into process memory for the equality guard.
    fn read_safe(&self) -> Option<String>;

    /// ONE `_copy_with_retry` attempt. Any failure is a [`CopyError`]; the
    /// bounded retry (2 attempts, 50 ms apart) is POLICY, not adapter
    /// behavior — a single attempt keeps the adapter stateless and testable.
    fn copy(&self, text: &str) -> Result<(), CopyError>;
}
