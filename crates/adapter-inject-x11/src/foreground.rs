//! X11 foreground seam (a5 §6.2) — `_x11_foreground` (focus_guard.py
//! L58-114) transcribed: `_NET_ACTIVE_WINDOW` via raw libX11 through the
//! runtime loader (no `x11rb`, no link-time `-lX11`, no root privileges).
//!
//! NULL display (Wayland-only / headless), a missing atom (no EWMH), a
//! non-zero property status, or zero items all read as `None` — callers
//! DEGRADE honestly instead of guessing (focus `check()` fails open,
//! `unchanged()` fails closed on exactly this value).

use wl_app::ports::focus::{ForegroundPort, WindowToken};

/// The X11 foreground reader (stateless unit — one display open/close per
/// call, Python parity).
#[derive(Debug, Default, Clone, Copy)]
pub struct X11Foreground;

impl ForegroundPort for X11Foreground {
    fn foreground(&self) -> Option<WindowToken> {
        foreground_impl()
    }
}

/// `_NET_ACTIVE_WINDOW` reader (focus_guard.py L58-114). `XA_WINDOW = 6`
/// (Python L99), offset 0, length 1, delete 0 — one property fetch, first
/// item only, `XFree` + `XCloseDisplay` armed as RAII guards in Python's
/// `finally` order (property FIRST, display LAST).
#[cfg(target_os = "linux")]
fn foreground_impl() -> Option<WindowToken> {
    use std::ffi::{c_char, c_int, c_ulong, c_void};
    use std::ptr;

    use crate::loader::{
        x11, DisplayGuard, PropertyGuard, XCloseDisplayFn, XDefaultRootWindowFn, XFreeFn,
        XGetWindowPropertyFn, XInternAtomFn, XOpenDisplayFn,
    };

    /// `XA_WINDOW` — the requested property type (focus_guard L99).
    const XA_WINDOW: c_ulong = 6;

    let library = x11()?;
    let open = library.get::<XOpenDisplayFn>("XOpenDisplay")?;
    let close = library.get::<XCloseDisplayFn>("XCloseDisplay")?;
    let root_window = library.get::<XDefaultRootWindowFn>("XDefaultRootWindow")?;
    let intern_atom = library.get::<XInternAtomFn>("XInternAtom")?;
    let get_property = library.get::<XGetWindowPropertyFn>("XGetWindowProperty")?;
    let free = library.get::<XFreeFn>("XFree")?;

    // SAFETY: NULL name = `DISPLAY` (focus_guard L87); NULL result is the
    // Wayland/headless case — return BEFORE any handle is armed (nothing to
    // close, no guard needed).
    let display = unsafe { open(ptr::null()) };
    if display.is_null() {
        return None;
    }
    // RAII: closes LAST (declared first, so it drops after `prop` — Python's
    // `finally` frees the property before closing the display, L107-114).
    let _display = DisplayGuard::new(display, close);

    let atom_name = b"_NET_ACTIVE_WINDOW\0";
    // SAFETY: NUL-terminated literal; `only_if_exists = 1` (focus_guard L90)
    // means a session without EWMH yields atom 0 instead of creating one.
    let atom = unsafe { intern_atom(display, atom_name.as_ptr().cast::<c_char>(), 1) };
    if atom == 0 {
        return None;
    }
    // SAFETY: display is open; `XDefaultRootWindow` reads only the display.
    let root = unsafe { root_window(display) };

    let mut actual_type: c_ulong = 0;
    let mut actual_format: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut prop: *mut c_void = ptr::null_mut();
    // SAFETY: every out-pointer is a live local; long_length 1 requests
    // exactly one item; req_type XA_WINDOW filters the type server-side.
    let status = unsafe {
        get_property(
            display,
            root,
            atom,
            0,
            1,
            0,
            XA_WINDOW,
            &mut actual_type,
            &mut actual_format,
            &mut nitems,
            &mut bytes_after,
            &mut prop,
        )
    };
    // RAII: `XFree` runs exactly once when (and only when) the server handed
    // us a buffer — including the early `None` returns below (Python L107-110).
    let _property = PropertyGuard::new(prop, free);
    if status != 0 || prop.is_null() || nitems == 0 {
        return None;
    }
    // SAFETY: req_type matched `XA_WINDOW` and `nitems >= 1`, so the buffer
    // holds at least one `Window` (c_ulong) — read the FIRST item only.
    let token = unsafe { *(prop.cast::<c_ulong>()) };
    if token == 0 {
        None
    } else {
        // `c_ulong` IS `u64` on every supported Linux target — the alias is
        // transparent, so this is the same value as `WindowToken`.
        Some(token)
    }
}

/// Non-Windows stub: no X display stack — focus honestly unobservable.
#[cfg(not(target_os = "linux"))]
fn foreground_impl() -> Option<WindowToken> {
    None
}
