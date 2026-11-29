//! Win32 foreground seam (a5 §6.1) — `GetForegroundWindow()` behind the
//! [`ForegroundPort`] port, the mockable seam Python wraps at
//! `_windows_foreground` (focus_guard.py L47-55).
//!
//! Reads are pure identity: NULL → `None` (unobservable right now → the
//! guard degrades open, never blocks), any handle → an opaque
//! [`WindowToken`]. Nothing here focuses, raises, titles, or enumerates a
//! window.

use wl_app::ports::focus::{ForegroundPort, WindowToken};

/// The Win32 foreground reader (stateless unit).
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32Foreground;

impl ForegroundPort for Win32Foreground {
    fn foreground(&self) -> Option<WindowToken> {
        foreground_impl()
    }
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn GetForegroundWindow() -> *mut std::ffi::c_void;
}

/// SAFETY: `GetForegroundWindow` takes no arguments and borrows nothing;
/// the returned handle is widened as an opaque token (HWND fits `usize`,
/// `usize` fits `u64` on every supported width) and never dereferenced.
#[cfg(windows)]
fn foreground_impl() -> Option<WindowToken> {
    // SAFETY: see above — no pointer is followed, only compared to NULL.
    let handle = unsafe { GetForegroundWindow() };
    if handle.is_null() {
        None
    } else {
        Some(handle as usize as WindowToken)
    }
}

/// Non-Windows (stub): no Win32 seam exists, so focus is honestly
/// unobservable — `check()` fails open, `unchanged()` fails closed.
#[cfg(not(windows))]
fn foreground_impl() -> Option<WindowToken> {
    None
}
