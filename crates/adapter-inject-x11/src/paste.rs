//! XTEST paste keystroke (a5 §6.2) — `linux_hotkey.send_paste` (L312-333)
//! transcribed: load → `XOpenDisplay(NULL)` → `XKeysymToKeycode` for
//! Control-L and `v` → `XTestFakeKeyEvent` ctrl↓, v↓, v↑, ctrl↑ →
//! `XFlush` → `XCloseDisplay` (RAII on every path).
//!
//! Every failure is a typed `Err` (`Unavailable` — no library, no display,
//! no symbol): the USER sees the single policy surface
//! "Could not send the paste keystroke to the active window." while the
//! specific cause stays available for a debug sink the composition root may
//! attach (never a panic — a Wayland/headless session must degrade, a5 §8).

use wl_app::error::InjectionError;
use wl_app::ports::injection::{InjectorPort, InputEvent};

/// `XK_Control_L` — keysym, exactly `linux_hotkey.KEYSYM_CONTROL_L` (L34).
#[cfg(target_os = "linux")]
const KEYSYM_CONTROL_L: std::ffi::c_ulong = 0xFFE3;
/// `ord("v")` — keysym of the paste letter (linux_hotkey L326).
#[cfg(target_os = "linux")]
const KEYSYM_V: std::ffi::c_ulong = 0x76;

/// The Linux injection sink: stateless, display-per-call (Python opens and
/// closes one display per `send_paste` — no session state to leak).
#[derive(Debug, Default, Clone, Copy)]
pub struct X11Injector;

impl InjectorPort for X11Injector {
    fn send_input_chunk(&self, _events: &[InputEvent]) -> Result<(), InjectionError> {
        // VERBATIM Python parity: `if os.name != "nt": return 0`
        // (auto_typer L225) — the Linux sender is the clipboard-paste path;
        // this silent acceptance keeps the port shape identical while
        // composition (a5 §7 `default_sender`) guarantees the Unicode path
        // is never dispatched here. No OS call, no event list, no state.
        Ok(())
    }

    fn send_paste_key(&self) -> Result<(), InjectionError> {
        send_paste_key_impl()
    }

    fn is_windows(&self) -> bool {
        // This sink is the X11 stack on EVERY host — even a Windows build of
        // this crate has no `SendInput` — so policy must never route the
        // Win32 event paths through it.
        false
    }
}

#[cfg(target_os = "linux")]
fn send_paste_key_impl() -> Result<(), InjectionError> {
    use std::ptr;

    use crate::loader::{
        x11, xtst, DisplayGuard, XCloseDisplayFn, XFlushFn, XKeysymToKeycodeFn, XOpenDisplayFn,
        XTestFakeKeyEventFn,
    };

    // Missing libX11/libXtst → the "Could not load the X11 input libraries"
    // class (linux_hotkey L320) — typed, not stringly; policy rewraps.
    let library = x11().ok_or(InjectionError::Unavailable)?;
    let xtest = xtst().ok_or(InjectionError::Unavailable)?;
    let open = library
        .get::<XOpenDisplayFn>("XOpenDisplay")
        .ok_or(InjectionError::Unavailable)?;
    let close = library
        .get::<XCloseDisplayFn>("XCloseDisplay")
        .ok_or(InjectionError::Unavailable)?;
    let keysym_to_keycode = library
        .get::<XKeysymToKeycodeFn>("XKeysymToKeycode")
        .ok_or(InjectionError::Unavailable)?;
    let flush = library
        .get::<XFlushFn>("XFlush")
        .ok_or(InjectionError::Unavailable)?;
    let fake_key = xtest
        .get::<XTestFakeKeyEventFn>("XTestFakeKeyEvent")
        .ok_or(InjectionError::Unavailable)?;

    // SAFETY: NULL name = the `DISPLAY` environment (linux_hotkey L321); a
    // NULL result is the Wayland/headless case and closes nothing.
    let display = unsafe { open(ptr::null()) };
    if display.is_null() {
        return Err(InjectionError::Unavailable);
    }
    // RAII: `XCloseDisplay` runs on success AND error returns (Python's
    // `finally` at L332-333), always AFTER the flush below.
    let _display = DisplayGuard::new(display, close);

    // SAFETY: keycodes come from the same live display; `u8 → c_uint`
    // widens exactly like Python's `c_ubyte` restype feeding `c_uint`.
    unsafe {
        let ctrl = keysym_to_keycode(display, KEYSYM_CONTROL_L);
        let v = keysym_to_keycode(display, KEYSYM_V);
        fake_key(display, u32::from(ctrl), 1, 0);
        fake_key(display, u32::from(v), 1, 0);
        fake_key(display, u32::from(v), 0, 0);
        fake_key(display, u32::from(ctrl), 0, 0);
        // SAFETY: flushes the queued XTEST requests before the display closes.
        let _ = flush(display);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn send_paste_key_impl() -> Result<(), InjectionError> {
    Err(InjectionError::Unavailable)
}
