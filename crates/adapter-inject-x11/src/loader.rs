//! Hand-written runtime loader (a5 §6.2) — `dlopen`/`dlsym` with ZERO new
//! crates (no `libloading`, no link-time `-lX11`), mirroring Python's
//! `ctypes.CDLL` + `find_library("X11")` laziness: a missing library or
//! symbol is `None`, never a panic or an abort.
//!
//! Handles are cached process-wide and NEVER `dlclose`d — exactly Python's
//! module-level `_x11_lib` / `_xtst_lib` cache (linux_hotkey L122-168): an
//! unloaded libX11 would silently reset the `XInitThreads` state the paste
//! and foreground seams share. `dlerror` is deliberately NOT imported: this
//! crate never formats an error message (no transcript, no OS strings —
//! callers degrade to typed `None`/`Err`).
#![cfg(target_os = "linux")]

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CString};
use std::sync::OnceLock;

/// `RTLD_LAZY` — resolve symbols on first use (glibc value; Python's
/// `ctypes.CDLL` default).
const RTLD_LAZY: c_int = 0x0001;

/// libX11/libXtst signatures, transcribed 1:1 from the `argtypes`/`restype`
/// declarations in `focus_guard.py` (L72-86) and `linux_hotkey.py`
/// (L138-167) — the ABI single point of truth for every call in this crate.
pub(crate) type XOpenDisplayFn = unsafe extern "C" fn(display: *const c_char) -> *mut c_void;
pub(crate) type XCloseDisplayFn = unsafe extern "C" fn(display: *mut c_void) -> c_int;
pub(crate) type XInitThreadsFn = unsafe extern "C" fn() -> c_ulong;
pub(crate) type XDefaultRootWindowFn = unsafe extern "C" fn(display: *mut c_void) -> c_ulong;
pub(crate) type XInternAtomFn = unsafe extern "C" fn(
    display: *mut c_void,
    name: *const c_char,
    only_if_exists: c_int,
) -> c_ulong;
pub(crate) type XGetWindowPropertyFn = unsafe extern "C" fn(
    display: *mut c_void,
    window: c_ulong,
    property: c_ulong,
    long_offset: c_long,
    long_length: c_long,
    delete: c_int,
    requested_type: c_ulong,
    actual_type: *mut c_ulong,
    actual_format: *mut c_int,
    nitems: *mut c_ulong,
    bytes_after: *mut c_ulong,
    prop: *mut *mut c_void,
) -> c_int;
pub(crate) type XKeysymToKeycodeFn =
    unsafe extern "C" fn(display: *mut c_void, keysym: c_ulong) -> u8;
pub(crate) type XFlushFn = unsafe extern "C" fn(display: *mut c_void) -> c_int;
pub(crate) type XFreeFn = unsafe extern "C" fn(memory: *mut c_void) -> c_int;
pub(crate) type XTestFakeKeyEventFn = unsafe extern "C" fn(
    display: *mut c_void,
    keycode: c_uint,
    press: c_int,
    delay: c_ulong,
) -> c_int;

// glibc ≥ 2.34 (the ubuntu-latest floor) exports `dlopen`/`dlsym` from
// `libc.so.6`, while `libdl`'s compatibility stub keeps `-ldl` linkable on
// older glibc — declaring it covers both without a build-script probe.
#[link(name = "dl")]
extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// An owned (well: intentionally leaked — see module doc) `dlopen` handle.
pub(crate) struct Library {
    handle: *mut c_void,
}

// SAFETY: a glibc `dlopen` handle is process-wide state addressed only with
// the POSIX-thread-safe `dlsym` (pure lookup, no mutation); this crate never
// calls `dlclose`, so the handle cannot dangle under concurrent readers.
unsafe impl Send for Library {}
// SAFETY: same argument as `Send` — only `dlsym(&self)` is performed.
unsafe impl Sync for Library {}

impl Library {
    /// Resolve the FIRST soname that loads (try-list parity with Python's
    /// `find_library(name) or soname` fallback) — `None` when every candidate
    /// is absent (degrade; never abort).
    pub(crate) fn open(sonames: &[&str]) -> Option<Library> {
        for soname in sonames {
            let Ok(name) = CString::new(*soname) else {
                continue;
            };
            // SAFETY: NUL-terminated name, `RTLD_LAZY` is a defined flag;
            // NULL return means "not found" and is checked before use.
            let handle = unsafe { dlopen(name.as_ptr(), RTLD_LAZY) };
            if !handle.is_null() {
                return Some(Library { handle });
            }
        }
        None
    }

    /// `dlsym` → typed function pointer. `None` = symbol missing. The ONLY
    /// generic instantiation is a function pointer (pointer-sized), so
    /// `transmute_copy` cannot move bytes past `symbol` — a WRONG signature
    /// would still be UB, which is why every alias above is transcribed from
    /// the Python declarations instead of being guessed.
    pub(crate) fn get<T>(&self, symbol: &str) -> Option<T> {
        let name = CString::new(symbol).ok()?;
        // SAFETY: the handle is ours and alive (never closed); a NULL result
        // is the documented "no such symbol" case, filtered before the cast.
        let address = unsafe { dlsym(self.handle, name.as_ptr()) };
        if address.is_null() {
            return None;
        }
        // SAFETY: see the method doc — `T` is a function pointer at every
        // call site, sized identically to the `*mut c_void` returned.
        Some(unsafe { std::mem::transmute_copy(&address) })
    }
}

static X11: OnceLock<Option<Library>> = OnceLock::new();
static XTST: OnceLock<Option<Library>> = OnceLock::new();

/// libX11, loaded once (linux_hotkey `_x11` parity, sonames from L134).
/// `XInitThreads()` runs inside the FIRST initialization, before any other
/// Xlib call this crate makes (linux_hotkey L137) — the paste path and the
/// foreground seam may live on different threads.
pub(crate) fn x11() -> Option<&'static Library> {
    X11.get_or_init(|| {
        let library = Library::open(&["libX11.so.6", "libX11.so"])?;
        if let Some(init_threads) = library.get::<XInitThreadsFn>("XInitThreads") {
            // SAFETY: zero-argument initializer; the return value (Xlib's
            // "already initialized" errno-style code) carries nothing we use.
            unsafe {
                let _ = init_threads();
            }
        }
        Some(library)
    })
    .as_ref()
}

/// libXtst, loaded once (`linux_hotkey._xtst`, soname from L165) — only the
/// paste keystroke needs it.
pub(crate) fn xtst() -> Option<&'static Library> {
    XTST.get_or_init(|| Library::open(&["libXtst.so.6", "libXtst.so"]))
        .as_ref()
}

/// RAII display close: `XCloseDisplay` runs EXACTLY once on every path —
/// success, error return, or unwind (Python's `finally`, focus_guard L107-114
/// / linux_hotkey L332-333). Declaration order matters at call sites: create
/// this BEFORE any property guard so the property frees FIRST and the
/// display closes LAST (Python's close order reversed).
pub(crate) struct DisplayGuard {
    display: *mut c_void,
    close: XCloseDisplayFn,
}

impl DisplayGuard {
    pub(crate) fn new(display: *mut c_void, close: XCloseDisplayFn) -> Self {
        Self { display, close }
    }
}

impl Drop for DisplayGuard {
    fn drop(&mut self) {
        if !self.display.is_null() {
            // SAFETY: the handle came from a successful `XOpenDisplay` and
            // has not been closed (this guard owns the only close).
            unsafe {
                let _ = (self.close)(self.display);
            }
        }
    }
}

/// RAII property free: `XFree` runs EXACTLY once when (and only when) the
/// server returned a buffer — NULL stays NULL (Python's `if prop:` check at
/// focus_guard L110). Declare AFTER [`DisplayGuard`] so the property frees
/// FIRST and the display closes LAST.
pub(crate) struct PropertyGuard {
    memory: *mut c_void,
    free: XFreeFn,
}

impl PropertyGuard {
    pub(crate) fn new(memory: *mut c_void, free: XFreeFn) -> Self {
        Self { memory, free }
    }
}

impl Drop for PropertyGuard {
    fn drop(&mut self) {
        if !self.memory.is_null() {
            // SAFETY: non-NULL means `XGetWindowProperty` handed us a server
            // buffer we own exactly once (never freed elsewhere).
            unsafe {
                let _ = (self.free)(self.memory);
            }
        }
    }
}
