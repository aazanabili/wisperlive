//! Win32 `RegisterHotKey` global shortcut adapter (`windows_hotkey.py` parity).
//!
//! Validates shortcuts first via `wl_app::parse_win32_shortcut` on all platforms,
//! then runs a dedicated `GetMessageW` pump with bounded 2 s thread join.

use std::fmt;
#[cfg(windows)]
use std::panic::{catch_unwind, AssertUnwindSafe};
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::mpsc::{channel, Receiver, Sender};
#[cfg(windows)]
use std::sync::{Arc, Mutex, MutexGuard};
#[cfg(windows)]
use std::time::Duration;

use wl_app::{parse_win32_shortcut, GlobalHotkeyPort, HotkeyCallback, HotkeyError};

#[cfg(windows)]
const HOTKEY_ID: i32 = 1;
#[cfg(windows)]
const WM_HOTKEY: u32 = 0x0312;
#[cfg(windows)]
const WM_QUIT: u32 = 0x0012;
#[cfg(windows)]
const ERROR_HOTKEY_ALREADY_REGISTERED: u32 = 1409;
#[cfg(windows)]
const STOP_DEADLINE: Duration = Duration::from_secs(2);

#[cfg(windows)]
struct ActiveHotkey {
    stop: Arc<AtomicBool>,
    thread_id: u32,
    done: Receiver<()>,
    handle: std::thread::JoinHandle<()>,
}

#[derive(Default)]
pub struct Win32GlobalHotkey {
    #[cfg(windows)]
    active: Mutex<Option<ActiveHotkey>>,
}

impl Win32GlobalHotkey {
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for Win32GlobalHotkey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Win32GlobalHotkey").finish()
    }
}

impl Drop for Win32GlobalHotkey {
    fn drop(&mut self) {
        self.unregister();
    }
}

impl GlobalHotkeyPort for Win32GlobalHotkey {
    fn register(&self, shortcut: &str, on_trigger: HotkeyCallback) -> Result<(), HotkeyError> {
        let parsed = parse_win32_shortcut(shortcut)?;
        register_impl(self, parsed.modifiers, parsed.virtual_key, on_trigger)
    }

    fn unregister(&self) {
        unregister_impl(self);
    }
}

#[cfg(windows)]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(windows)]
fn register_impl(
    adapter: &Win32GlobalHotkey,
    modifiers: u32,
    virtual_key: u32,
    on_trigger: HotkeyCallback,
) -> Result<(), HotkeyError> {
    unregister_impl(adapter);

    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = channel::<Result<u32, HotkeyError>>();
    let (done_tx, done_rx) = channel::<()>();

    let handle = std::thread::Builder::new()
        .name("wl-win32-hotkey".to_owned())
        .spawn({
            let stop_flag = Arc::clone(&stop);
            move || {
                hotkey_loop(
                    modifiers,
                    virtual_key,
                    on_trigger,
                    stop_flag,
                    ready_tx,
                    done_tx,
                )
            }
        })
        .map_err(|_| HotkeyError::RegistrationFailed)?;

    match ready_rx.recv_timeout(STOP_DEADLINE) {
        Ok(Ok(thread_id)) => {
            *lock(&adapter.active) = Some(ActiveHotkey {
                stop,
                thread_id,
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

#[cfg(not(windows))]
fn register_impl(
    _adapter: &Win32GlobalHotkey,
    _modifiers: u32,
    _virtual_key: u32,
    _on_trigger: HotkeyCallback,
) -> Result<(), HotkeyError> {
    Err(HotkeyError::Unavailable)
}

#[cfg(windows)]
fn unregister_impl(adapter: &Win32GlobalHotkey) {
    let taken = { lock(&adapter.active).take() };
    let Some(active) = taken else {
        return;
    };
    active.stop.store(true, Ordering::SeqCst);
    // SAFETY: `thread_id` came from `GetCurrentThreadId` on our own message thread.
    unsafe {
        let _ = PostThreadMessageW(active.thread_id, WM_QUIT, 0, 0);
    }
    if active.done.recv_timeout(STOP_DEADLINE).is_ok() {
        let _ = active.handle.join();
    }
}

#[cfg(not(windows))]
fn unregister_impl(_adapter: &Win32GlobalHotkey) {}

#[cfg(windows)]
struct DoneSignal(Sender<()>);

#[cfg(windows)]
impl Drop for DoneSignal {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[cfg(windows)]
fn hotkey_loop(
    modifiers: u32,
    virtual_key: u32,
    on_trigger: HotkeyCallback,
    stop: Arc<AtomicBool>,
    ready: Sender<Result<u32, HotkeyError>>,
    done: Sender<()>,
) {
    let _done = DoneSignal(done);
    // SAFETY: registering thread-owned hotkey (NULL HWND); `RegisterHotKey` and
    // `UnregisterHotKey` execute symmetrically on this single thread.
    let registered = unsafe { RegisterHotKey(ptr::null_mut(), HOTKEY_ID, modifiers, virtual_key) };
    if registered == 0 {
        let err_code = unsafe { GetLastError() };
        let mapped = if err_code == ERROR_HOTKEY_ALREADY_REGISTERED {
            HotkeyError::AlreadyRegistered
        } else {
            HotkeyError::RegistrationFailed
        };
        let _ = ready.send(Err(mapped));
        return;
    }

    // SAFETY: returns calling OS thread identifier; no pointers cross boundary.
    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = ready.send(Ok(thread_id));

    let mut message = Msg::empty();
    while !stop.load(Ordering::SeqCst) {
        // SAFETY: `Msg` matches full Win32 `MSG` layout; NULL HWND pumps thread queue.
        let status = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
        if status <= 0 {
            break;
        }
        if message.message == WM_HOTKEY && message.w_param == HOTKEY_ID as usize {
            let _ = catch_unwind(AssertUnwindSafe(|| on_trigger()));
        }
    }

    // SAFETY: pairs 1:1 with successful `RegisterHotKey` on this same thread.
    unsafe {
        let _ = UnregisterHotKey(ptr::null_mut(), HOTKEY_ID);
    }
}

#[cfg(windows)]
#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[cfg(windows)]
#[repr(C)]
struct Msg {
    hwnd: *mut std::ffi::c_void,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
    l_private: u32,
}

#[cfg(windows)]
impl Msg {
    fn empty() -> Self {
        Self {
            hwnd: ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
            l_private: 0,
        }
    }
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn RegisterHotKey(hwnd: *mut std::ffi::c_void, id: i32, fs_modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: *mut std::ffi::c_void, id: i32) -> i32;
    fn GetMessageW(
        lp_msg: *mut Msg,
        hwnd: *mut std::ffi::c_void,
        w_msg_filter_min: u32,
        w_msg_filter_max: u32,
    ) -> i32;
    fn PostThreadMessageW(id_thread: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetLastError() -> u32;
}
