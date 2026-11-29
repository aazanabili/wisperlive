//! Standalone Win32 notification-area tray icon (`Shell_NotifyIconW` + popup menu).
//!
//! Independent of `iced` or any window crate so the tray remains active even if
//! the window is hidden (`Phase 22`, R-U6 conditional Polish item).

use std::fmt;
#[cfg(windows)]
use std::panic::{catch_unwind, AssertUnwindSafe};
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use std::sync::mpsc::{channel, Receiver, Sender};
#[cfg(windows)]
use std::sync::{Mutex, MutexGuard};
#[cfg(windows)]
use std::time::Duration;

use wl_app::{TrayAction, TrayActionHandler, TrayError, TrayMenuItem, TrayPort, TRAY_DISPLAY_NAME};

#[cfg(windows)]
use crate::tray_ffi::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCurrentThreadId, GetCursorPos, GetMessageW, GetModuleHandleW, Msg,
    NotifyIconDataW, Point, PostQuitMessage, PostThreadMessageW, RegisterClassExW,
    SetForegroundWindow, Shell_NotifyIconW, TrackPopupMenuEx, TranslateMessage, UnregisterClassW,
    WndClassExW, NIM_ADD, NIM_DELETE, TPM_NONOTIFY, TPM_RETURNCMD, WM_DESTROY, WM_LBUTTONDBLCLK,
    WM_QUIT, WM_RBUTTONUP, WM_USER_TRAY,
};

#[cfg(windows)]
const STOP_DEADLINE: Duration = Duration::from_secs(2);

#[cfg(windows)]
struct ActiveTray {
    thread_id: u32,
    done: Receiver<()>,
    handle: std::thread::JoinHandle<()>,
}

#[derive(Default)]
pub struct Win32Tray {
    #[cfg(windows)]
    active: Mutex<Option<ActiveTray>>,
}

impl Win32Tray {
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for Win32Tray {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Win32Tray").finish()
    }
}

impl Drop for Win32Tray {
    fn drop(&mut self) {
        self.stop();
    }
}

impl TrayPort for Win32Tray {
    fn start(&self, items: &[TrayMenuItem], on_action: TrayActionHandler) -> Result<(), TrayError> {
        let _ = (TRAY_DISPLAY_NAME, TrayAction::Quit);
        start_impl(self, items.to_vec(), on_action)
    }

    fn stop(&self) {
        stop_impl(self);
    }
}

#[cfg(windows)]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(windows)]
fn start_impl(
    tray: &Win32Tray,
    items: Vec<TrayMenuItem>,
    on_action: TrayActionHandler,
) -> Result<(), TrayError> {
    stop_impl(tray);
    let (ready_tx, ready_rx) = channel::<Result<u32, TrayError>>();
    let (done_tx, done_rx) = channel::<()>();

    let handle = std::thread::Builder::new()
        .name("wl-win32-tray".to_owned())
        .spawn(move || tray_loop(items, on_action, ready_tx, done_tx))
        .map_err(|_| TrayError::Failed)?;

    match ready_rx.recv_timeout(STOP_DEADLINE) {
        Ok(Ok(thread_id)) => {
            *lock(&tray.active) = Some(ActiveTray {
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
            let _ = handle.join();
            Err(TrayError::Failed)
        }
    }
}

#[cfg(not(windows))]
fn start_impl(
    _tray: &Win32Tray,
    _items: Vec<TrayMenuItem>,
    _on_action: TrayActionHandler,
) -> Result<(), TrayError> {
    Err(TrayError::Unavailable)
}

#[cfg(windows)]
fn stop_impl(tray: &Win32Tray) {
    let taken = { lock(&tray.active).take() };
    let Some(active) = taken else {
        return;
    };
    unsafe {
        let _ = PostThreadMessageW(active.thread_id, WM_QUIT, 0, 0);
    }
    if active.done.recv_timeout(STOP_DEADLINE).is_ok() {
        let _ = active.handle.join();
    }
}

#[cfg(not(windows))]
fn stop_impl(_tray: &Win32Tray) {}

#[cfg(windows)]
struct DoneSignal(Sender<()>);
#[cfg(windows)]
impl Drop for DoneSignal {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[cfg(windows)]
thread_local! {
    static TRAY_STATE: std::cell::RefCell<Option<(Vec<TrayMenuItem>, TrayActionHandler)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(windows)]
fn tray_loop(
    items: Vec<TrayMenuItem>,
    on_action: TrayActionHandler,
    ready: Sender<Result<u32, TrayError>>,
    done: Sender<()>,
) {
    let _done = DoneSignal(done);
    TRAY_STATE.with(|slot| *slot.borrow_mut() = Some((items, on_action)));

    let class_name: Vec<u16> = "WhisperLiveTrayWnd\0".encode_utf16().collect();
    let h_instance = unsafe { GetModuleHandleW(ptr::null()) };
    let wnd_class = WndClassExW {
        cb_size: std::mem::size_of::<WndClassExW>() as u32,
        lpfn_wnd_proc: Some(tray_wnd_proc),
        h_instance,
        lpsz_class_name: class_name.as_ptr(),
        ..WndClassExW::zeroed()
    };
    let atom = unsafe { RegisterClassExW(&wnd_class) };
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            h_instance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        cleanup_class(atom, &class_name, h_instance);
        let _ = ready.send(Err(TrayError::Failed));
        return;
    }

    let mut nid = NotifyIconDataW::new(hwnd);
    if unsafe { Shell_NotifyIconW(NIM_ADD, &mut nid) } == 0 {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        cleanup_class(atom, &class_name, h_instance);
        let _ = ready.send(Err(TrayError::Unavailable));
        return;
    }

    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = ready.send(Ok(thread_id));

    let mut msg = Msg::empty();
    while unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }

    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &mut nid);
        let _ = DestroyWindow(hwnd);
    }
    cleanup_class(atom, &class_name, h_instance);
}

#[cfg(windows)]
fn cleanup_class(atom: u16, class_name: &[u16], h_instance: *mut std::ffi::c_void) {
    if atom != 0 {
        unsafe {
            let _ = UnregisterClassW(class_name.as_ptr(), h_instance);
        }
    }
    TRAY_STATE.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(windows)]
extern "system" fn tray_wnd_proc(
    hwnd: *mut std::ffi::c_void,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if msg == WM_USER_TRAY {
            let event = l_param as usize;
            if event == WM_LBUTTONDBLCLK {
                dispatch_action(TrayAction::ShowWindow);
            } else if event == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
        } else if msg == WM_DESTROY {
            unsafe { PostQuitMessage(0) };
        }
    }));
    unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
}

#[cfg(windows)]
fn dispatch_action(action: TrayAction) {
    TRAY_STATE.with(|slot| {
        if let Ok(guard) = slot.try_borrow() {
            if let Some((_, handler)) = guard.as_ref() {
                handler(action);
            }
        }
    });
}

#[cfg(windows)]
fn show_context_menu(hwnd: *mut std::ffi::c_void) {
    let items_snapshot = TRAY_STATE.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|(items, _)| items.clone()))
    });
    let Some(items) = items_snapshot else {
        return;
    };
    let hmenu = unsafe { CreatePopupMenu() };
    if hmenu.is_null() {
        return;
    }
    for (idx, item) in items.iter().enumerate() {
        let wide: Vec<u16> = item
            .label
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = AppendMenuW(hmenu, 0, idx + 1, wide.as_ptr());
        }
    }
    let mut pt = Point { x: 0, y: 0 };
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
    }
    let cmd = unsafe {
        TrackPopupMenuEx(
            hmenu,
            TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            hwnd,
            ptr::null(),
        )
    };
    unsafe {
        let _ = DestroyMenu(hmenu);
    }
    if cmd > 0 {
        if let Some(selected) = items.get((cmd - 1) as usize) {
            dispatch_action(selected.action);
        }
    }
}
