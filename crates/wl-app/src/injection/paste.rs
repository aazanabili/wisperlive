//! Classic one-shot `paste_text` with its ONE restore timer (plan
//! rust-rewrite-phase18-injection, a5 §4) — a faithful mirror of
//! `auto_typer.py` L49-104 at the port seam.
//!
//! WHY policy-only: the ordering IS the safety property — read-safe FIRST
//! (an unreadable clipboard proceeds without a restore instead of failing),
//! copy-with-retry BEFORE ANY KEYSTROKE (stale content can never be pasted),
//! settle, send, and the restore scheduled in the `finally` equivalent
//! EVEN WHEN the send failed (the clipboard still holds our text). The
//! restore job carries the equality guard so a user copy made during the
//! delay is never clobbered. No phrase, clipboard value, or failure detail
//! ever reaches a log line here — `wl-app` has no logger, and none is faked.

use std::sync::Arc;

use crate::error::InjectionError;
use crate::ports::clipboard::ClipboardPort;
use crate::ports::injection::{InjectorPort, RestoreSchedulerPort, SleeperPort};

use super::unicode::paste_key_events;
use super::{
    CLIPBOARD_RESTORE_DELAY, CLIPBOARD_RETRY_ATTEMPTS, CLIPBOARD_RETRY_DELAY, PASTE_SETTLE_DELAY,
};

/// Shared clipboard handle: the restore job runs on the detached timer
/// thread, so it must own (not borrow) the port — `Arc` is what lets the
/// job and the caller share ONE clipboard session without a lifetime tie
/// to the stack that scheduled it.
pub type SharedClipboard = Arc<dyn ClipboardPort + Send + Sync>;

/// The injected dependency set `paste_text` orchestrates over (a5 §4).
///
/// Borrowed for the synchronous stages, shared for the clipboard because
/// only it crosses the timer thread — mirrors Python where `_read_clipboard_`
/// helpers reach the module-global pyperclip from `threading.Timer`.
#[derive(Clone)]
pub struct PasteDeps<'a> {
    /// Unicode / paste-keystroke dispatch sink (its `is_windows` picks the
    /// platform dispatch path — Python `_send_paste_keystroke` L36-46).
    pub injector: &'a dyn InjectorPort,
    /// Clipboard session — cloned into the restore job.
    pub clipboard: SharedClipboard,
    /// Injected `time.sleep` (settle + copy-retry delays).
    pub sleeper: &'a dyn SleeperPort,
    /// Injected `threading.Timer(...).daemon = True` (ONE detached job).
    pub scheduler: &'a dyn RestoreSchedulerPort,
}

/// `paste_text` (auto_typer L49-63).
///
/// Order is pinned by parity and by a5 §8.4:
/// 1. empty → full no-op (ZERO clipboard reads, zero keystrokes);
/// 2. `read_safe()` → `None` proceeds WITHOUT a restore (degrade, don't block);
/// 3. copy-with-retry BEFORE any keystroke → [`InjectionError::ClipboardBusy`]
///    leaves the sink untouched (attempts == 2, one 50 ms delay between);
/// 4. settle 100 ms, then the platform paste dispatch;
/// 5. send failure → [`InjectionError::PasteKeyFailed`];
/// 6. the restore is ALWAYS scheduled (step 5 included) when the original
///    clipboard was readable — parity with Python's `finally`.
pub fn paste_text(deps: &PasteDeps<'_>, text: &str) -> Result<(), InjectionError> {
    if text.is_empty() {
        return Ok(());
    }
    let saved = deps.clipboard.read_safe();
    copy_with_retry(deps.clipboard.as_ref(), deps.sleeper, text)?;
    // Settle then dispatch inside the `try` equivalent (auto_typer L54-61):
    // the injected sleep cannot fail, so the wrap covers only the keystroke.
    deps.sleeper.sleep(PASTE_SETTLE_DELAY);
    let sent = send_paste_dispatch(deps.injector);
    schedule_restore(deps, saved, text);
    sent
}

/// `_copy_with_retry` (auto_typer L74-86): the bounded transient retry
/// lives in POLICY so every adapter (Win32, xclip, stub) gets exactly the
/// same 2 × 50 ms behavior. Any [`crate::ports::clipboard::CopyError`] —
/// busy or unavailable — maps to the ONE user-safe busy surface, before any
/// keystroke exists.
pub(crate) fn copy_with_retry(
    clipboard: &dyn ClipboardPort,
    sleeper: &dyn SleeperPort,
    text: &str,
) -> Result<(), InjectionError> {
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        if clipboard.copy(text).is_ok() {
            return Ok(());
        }
        if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
            sleeper.sleep(CLIPBOARD_RETRY_DELAY);
        }
    }
    Err(InjectionError::ClipboardBusy)
}

/// The paste dispatch seam, mirrored as two testable paths (a5 §4): a
/// Windows sink takes the `[CTRL↓, V↓, V↑, CTRL↑]` VK events through
/// `send_input_chunk`; any other sink takes the platform keystroke
/// (`linux_hotkey.send_paste` parity). Both failures surface as
/// [`InjectionError::PasteKeyFailed`] — the one user-safe message Python
/// wraps HotkeyError/OSError with (auto_typer L58-61).
pub(crate) fn send_paste_dispatch(injector: &dyn InjectorPort) -> Result<(), InjectionError> {
    let result = if injector.is_windows() {
        injector.send_input_chunk(&paste_key_events())
    } else {
        injector.send_paste_key()
    };
    result.map_err(|_| InjectionError::PasteKeyFailed)
}

/// `_schedule_restore` (auto_typer L89-104): `saved == None` schedules
/// NOTHING (nothing readable to restore); otherwise ONE detached job after
/// [`CLIPBOARD_RESTORE_DELAY`] whose equality guard decides at FIRE time —
/// `read_safe() == Some(text)` → copy the saved value back, else skip so a
/// user copy made in the window is never clobbered. A restore-copy failure
/// is a silent skip (Python catches it and logs at debug only — no surface
/// exists here, and inventing one would violate "no fake success, no log").
fn schedule_restore(deps: &PasteDeps<'_>, saved: Option<String>, text: &str) {
    let Some(saved) = saved else {
        return;
    };
    let expected = text.to_owned();
    let clipboard = Arc::clone(&deps.clipboard);
    deps.scheduler.schedule_once(
        CLIPBOARD_RESTORE_DELAY,
        Box::new(move || {
            restore_if_unchanged(clipboard.as_ref(), &saved, &expected);
        }),
    );
}

/// The equality guard shared by the classic restore and `SessionClipboard`
/// (auto_typer L97-99 / L163-164): restore ONLY when the clipboard still
/// holds exactly the text we put there.
pub(crate) fn restore_if_unchanged(clipboard: &dyn ClipboardPort, saved: &str, expected: &str) {
    if clipboard.read_safe().as_deref() == Some(expected) {
        let _ = clipboard.copy(saved);
    }
}
