//! X11 `XGrabKey` global shortcut adapter (`linux_hotkey.py` parity).

#[cfg(target_os = "linux")]
use std::ffi::{c_int, c_uint, c_ulong};
use std::fmt;
#[cfg(target_os = "linux")]
use std::panic::{catch_unwind, AssertUnwindSafe};
#[cfg(target_os = "linux")]
use std::ptr;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::mpsc::{channel, Receiver, Sender};
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex, MutexGuard};
#[cfg(target_os = "linux")]
use std::time::Duration;

use wl_app::{parse_x11_shortcut, GlobalHotkeyPort, HotkeyCallback, HotkeyError};
#[cfg(target_os = "linux")]
use wl_app::{x11_grab_masks, X11_LOCK_MASK, X11_NUMLOCK_MASK};

#[cfg(target_os = "linux")]
const KEY_PRESS: c_int = 2;
#[cfg(target_os = "linux")]
const GRAB_MODE_ASYNC: c_int = 1;
#[cfg(target_os = "linux")]
const STOP_DEADLINE: Duration = Duration::from_secs(2);

#[cfg(target_os = "linux")]
struct ActiveX11Hotkey {
    stop: Arc<AtomicBool>,
    done: Receiver<()>,
    handle: std::thread::JoinHandle<()>,
}

#[derive(Default)]
pub struct X11GlobalHotkey {
    #[cfg(target_os = "linux")]
    active: Mutex<Option<ActiveX11Hotkey>>,
}

impl X11GlobalHotkey {
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for X11GlobalHotkey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("X11GlobalHotkey").finish()
    }
}

impl Drop for X11GlobalHotkey {
    fn drop(&mut self) {
        self.unregister();
    }
}

impl GlobalHotkeyPort for X11GlobalHotkey {
    fn register(&self, shortcut: &str, on_trigger: HotkeyCallback) -> Result<(), HotkeyError> {
        let parsed = parse_x11_shortcut(shortcut)?;
        register_impl(self, parsed.modifiers, parsed.keysym, on_trigger)
    }

    fn unregister(&self) {
        unregister_impl(self);
    }
}

#[cfg(target_os = "linux")]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(target_os = "linux")]
struct DoneSignal(Sender<()>);
#[cfg(target_os = "linux")]
impl Drop for DoneSignal {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[cfg(target_os = "linux")]
fn register_impl(
    adapter: &X11GlobalHotkey,
    modifiers: u32,
    keysym: u64,
    on_trigger: HotkeyCallback,
) -> Result<(), HotkeyError> {
    unregister_impl(adapter);
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = channel::<Result<(), HotkeyError>>();
    let (done_tx, done_rx) = channel::<()>();

    let handle = std::thread::Builder::new()
        .name("wl-x11-hotkey".to_owned())
        .spawn({
            let stop_flag = Arc::clone(&stop);
            move || x11_loop(modifiers, keysym, on_trigger, stop_flag, ready_tx, done_tx)
        })
        .map_err(|_| HotkeyError::RegistrationFailed)?;

    match ready_rx.recv_timeout(STOP_DEADLINE) {
        Ok(Ok(())) => {
            *lock(&adapter.active) = Some(ActiveX11Hotkey {
                stop,
                done: done_rx,
                handle,
            });
            Ok(())
        }
        Ok(Err(err)) => {
            let _ = done_rx.recv_timeout(STOP_DEADLINE);
            let _ = handle.join();
            Err(err)
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            let _ = handle.join();
            Err(HotkeyError::RegistrationFailed)
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn register_impl(
    _adapter: &X11GlobalHotkey,
    _modifiers: u32,
    _keysym: u64,
    _on_trigger: HotkeyCallback,
) -> Result<(), HotkeyError> {
    Err(HotkeyError::Unavailable)
}

#[cfg(target_os = "linux")]
fn unregister_impl(adapter: &X11GlobalHotkey) {
    let taken = { lock(&adapter.active).take() };
    let Some(active) = taken else {
        return;
    };
    active.stop.store(true, Ordering::SeqCst);
    if active.done.recv_timeout(STOP_DEADLINE).is_ok() {
        let _ = active.handle.join();
    }
}

#[cfg(not(target_os = "linux"))]
fn unregister_impl(_adapter: &X11GlobalHotkey) {}

#[cfg(target_os = "linux")]
fn x11_loop(
    modifiers: u32,
    keysym: u64,
    on_trigger: HotkeyCallback,
    stop: Arc<AtomicBool>,
    ready: Sender<Result<(), HotkeyError>>,
    done: Sender<()>,
) {
    use crate::loader::{
        x11, DisplayGuard, XCloseDisplayFn, XDefaultRootWindowFn, XEventRaw, XGrabKeyFn,
        XKeysymToKeycodeFn, XNextEventFn, XOpenDisplayFn, XPendingFn, XSyncFn, XUngrabKeyFn,
    };

    let _done = DoneSignal(done);
    let Some(lib) = x11() else {
        let _ = ready.send(Err(HotkeyError::Unavailable));
        return;
    };
    let (Some(open), Some(close), Some(root_fn), Some(ks_to_kc), Some(grab), Some(ungrab)) = (
        lib.get::<XOpenDisplayFn>("XOpenDisplay"),
        lib.get::<XCloseDisplayFn>("XCloseDisplay"),
        lib.get::<XDefaultRootWindowFn>("XDefaultRootWindow"),
        lib.get::<XKeysymToKeycodeFn>("XKeysymToKeycode"),
        lib.get::<XGrabKeyFn>("XGrabKey"),
        lib.get::<XUngrabKeyFn>("XUngrabKey"),
    ) else {
        let _ = ready.send(Err(HotkeyError::Unavailable));
        return;
    };
    let (Some(pending), Some(next_event), Some(sync)) = (
        lib.get::<XPendingFn>("XPending"),
        lib.get::<XNextEventFn>("XNextEvent"),
        lib.get::<XSyncFn>("XSync"),
    ) else {
        let _ = ready.send(Err(HotkeyError::Unavailable));
        return;
    };

    let display = unsafe { open(ptr::null()) };
    if display.is_null() {
        let _ = ready.send(Err(HotkeyError::Unavailable));
        return;
    }
    let _display_guard = DisplayGuard::new(display, close);

    let root = unsafe { root_fn(display) };
    let keycode = unsafe { ks_to_kc(display, keysym as c_ulong) };
    if keycode == 0 {
        let _ = ready.send(Err(HotkeyError::RegistrationFailed));
        return;
    }

    let masks = x11_grab_masks(modifiers);
    for &mask in &masks {
        unsafe {
            let _ = grab(
                display,
                c_int::from(keycode),
                mask as c_uint,
                root,
                0,
                GRAB_MODE_ASYNC,
                GRAB_MODE_ASYNC,
            );
        }
    }
    unsafe {
        let _ = sync(display, 0);
    }
    let _ = ready.send(Ok(()));

    let ignore_mask = X11_LOCK_MASK | X11_NUMLOCK_MASK;
    while !stop.load(Ordering::SeqCst) {
        if unsafe { pending(display) } <= 0 {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let mut ev = XEventRaw::zeroed();
        unsafe {
            let _ = next_event(display, &mut ev);
        }
        if unsafe { ev.event_type } == KEY_PRESS {
            let key = unsafe { &*ev.key };
            if key.keycode == u32::from(keycode) && (key.state & !ignore_mask) == modifiers {
                let _ = catch_unwind(AssertUnwindSafe(|| on_trigger()));
            }
        }
    }

    for &mask in &masks {
        unsafe {
            let _ = ungrab(display, c_int::from(keycode), mask as c_uint, root);
        }
    }
    unsafe {
        let _ = sync(display, 0);
    }
}
