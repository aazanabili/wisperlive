//! Hand-written runtime `dlopen` loader for `libX11` (`linux_hotkey.py` L122-168 parity).

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CString};
use std::sync::OnceLock;

const RTLD_LAZY: c_int = 0x0001;

pub(crate) type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;
pub(crate) type XCloseDisplayFn = unsafe extern "C" fn(*mut c_void) -> c_int;
pub(crate) type XInitThreadsFn = unsafe extern "C" fn() -> c_ulong;
pub(crate) type XDefaultRootWindowFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;
pub(crate) type XKeysymToKeycodeFn = unsafe extern "C" fn(*mut c_void, c_ulong) -> u8;
pub(crate) type XGrabKeyFn =
    unsafe extern "C" fn(*mut c_void, c_int, c_uint, c_ulong, c_int, c_int, c_int) -> c_int;
pub(crate) type XUngrabKeyFn = unsafe extern "C" fn(*mut c_void, c_int, c_uint, c_ulong) -> c_int;
pub(crate) type XPendingFn = unsafe extern "C" fn(*mut c_void) -> c_int;
pub(crate) type XNextEventFn = unsafe extern "C" fn(*mut c_void, *mut XEventRaw) -> c_int;
pub(crate) type XSyncFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
pub(crate) type XErrorHandlerFn = unsafe extern "C" fn(*mut c_void, *mut XErrorEventHead) -> c_int;
/// `XErrorHandler XSetErrorHandler(XErrorHandler)` — nullable fn-ptr args/return
/// are ABI-exact as `Option<…>`.
pub(crate) type XSetErrorHandlerFn =
    unsafe extern "C" fn(Option<XErrorHandlerFn>) -> Option<XErrorHandlerFn>;

/// Head of `XErrorEvent` (Xlib `XErrorEvent` C ABI: `int type; Display*;
/// XID resourceid; unsigned long serial; u8 error_code; u8 request_code;
/// u8 minor_code`) — only the prefix is read inside an error-trap window.
#[repr(C)]
pub(crate) struct XErrorEventHead {
    pub error_type: c_int,
    pub display: *mut c_void,
    pub resource_id: c_ulong,
    pub serial: c_ulong,
    pub error_code: u8,
    pub request_code: u8,
    pub minor_code: u8,
}

#[repr(C)]
pub(crate) struct XKeyEventHead {
    pub event_type: c_int,
    pub serial: c_ulong,
    pub send_event: c_int,
    pub display: *mut c_void,
    pub window: c_ulong,
    pub root: c_ulong,
    pub subwindow: c_ulong,
    pub time: c_ulong,
    pub x: c_int,
    pub y: c_int,
    pub x_root: c_int,
    pub y_root: c_int,
    pub state: c_uint,
    pub keycode: c_uint,
    pub same_screen: c_int,
}

#[repr(C)]
pub(crate) union XEventRaw {
    pub event_type: c_int,
    pub key: std::mem::ManuallyDrop<XKeyEventHead>,
    pub _pad: [c_long; 24],
}

impl XEventRaw {
    pub(crate) fn zeroed() -> Self {
        Self { _pad: [0; 24] }
    }
}

#[link(name = "dl")]
extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

pub(crate) struct Library {
    handle: *mut c_void,
}

// SAFETY: glibc `dlopen` handles remain valid for process lifetime and `dlsym` is thread-safe.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    fn open(sonames: &[&str]) -> Option<Self> {
        for soname in sonames {
            let Ok(name) = CString::new(*soname) else {
                continue;
            };
            let handle = unsafe { dlopen(name.as_ptr(), RTLD_LAZY) };
            if !handle.is_null() {
                return Some(Self { handle });
            }
        }
        None
    }

    pub(crate) fn get<T>(&self, symbol: &str) -> Option<T> {
        let name = CString::new(symbol).ok()?;
        let address = unsafe { dlsym(self.handle, name.as_ptr()) };
        if address.is_null() {
            return None;
        }
        Some(unsafe { std::mem::transmute_copy(&address) })
    }
}

static X11: OnceLock<Option<Library>> = OnceLock::new();

pub(crate) fn x11() -> Option<&'static Library> {
    X11.get_or_init(|| {
        let library = Library::open(&["libX11.so.6", "libX11.so"])?;
        if let Some(init_threads) = library.get::<XInitThreadsFn>("XInitThreads") {
            unsafe {
                let _ = init_threads();
            }
        }
        Some(library)
    })
    .as_ref()
}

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
            unsafe {
                let _ = (self.close)(self.display);
            }
        }
    }
}
