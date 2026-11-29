//! `WH_KEYBOARD_LL` invalidation chain (a5 §6.1) — a faithful Rust port of
//! `focus_guard._hook_loop` (L234-274) with hand-written FFI only.
//!
//! THE SHARPEST SAFETY EDGE: the hook proc is an `extern "system"` boundary
//! — unwinding across it is undefined behavior — so the ENTIRE body is
//! `catch_unwind`-guarded and `CallNextHookEx` runs UNCONDITIONALLY: our
//! filter never swallows, reorders, or delays a real user key (a5 §8.3).
//! Raw `KBDLLHOOKSTRUCT.flags` are forwarded verbatim; the `LLKHF_INJECTED`
//! filter is POLICY (`wl-app`) — this proc stays a dumb, minimal flag pump.
//!
//! WHY thread-local state: `SetWindowsHookExW` takes a plain function
//! pointer — there is no user-context parameter — and a non-capturing
//! `extern "system" fn` cannot capture. The callback therefore lives in the
//! HOOK THREAD's own TLS (never a process-global singleton: no session
//! state in a static). `WH_KEYBOARD_LL` procs run only on the installing
//! thread's message loop, so exactly one thread ever reads it, and it is
//! freed only after the unhook attempt (Python's `_hook_proc` GC rule).

use wl_app::ports::focus::KeyHookPort;

#[cfg(windows)]
use std::cell::RefCell;
#[cfg(windows)]
use std::ffi::c_void;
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

/// The port's callback shape (kept identical to `KeyHookPort::start` so the
/// alias can never drift from the contract).
type Callback = Box<dyn Fn(u32) + Send + Sync>;

/// `WH_KEYBOARD_LL` (13) — the only hook id this adapter installs.
#[cfg(windows)]
const WH_KEYBOARD_LL: i32 = 13;
/// `HC_ACTION` (0) — the only `nCode` whose payload we may read.
#[cfg(windows)]
const HC_ACTION: i32 = 0;
/// `WM_QUIT` (0x12) — the message `stop()` posts to wake `GetMessageW`.
#[cfg(windows)]
const WM_QUIT: u32 = 0x0012;
/// The bounded stop deadline (a5 §3: "bounded (2 s join)").
#[cfg(windows)]
const STOP_DEADLINE: Duration = Duration::from_secs(2);

#[cfg(windows)]
/// Win32 `HHOOK` — an opaque hook-chain handle (never dereferenced, only
/// passed back to user32; named after the SDK type it mirrors).
type HookHandle = *mut c_void;

/// The ONE live chain state: the loop's stop flag, the thread id `stop()`
/// posts `WM_QUIT` to, the completion signal replacing Rust's untimed
/// `join`, and the handle itself.
#[cfg(windows)]
struct Run {
    stop: Arc<AtomicBool>,
    thread_id: Arc<Mutex<Option<u32>>>,
    done: Receiver<()>,
    handle: std::thread::JoinHandle<()>,
}

/// The Win32 key-hook chain: default-constructed, `start`/`stop` idempotent
/// (a second `start` while live is a no-op — ONE chain per process, a5 §8.3).
/// Non-Windows builds keep the type but every call is a documented no-op
/// (focus + TTL only — what [`wl_app::injection::focus_guard::HOOK_NOTE`] says once).
#[cfg(windows)]
#[derive(Default)]
pub struct Win32KeyHook {
    run: Mutex<Option<Run>>,
}

/// Non-Windows stub: no chain exists (the type stays nameable so
/// composition code compiles on every leg).
#[cfg(not(windows))]
#[derive(Default)]
pub struct Win32KeyHook;

impl KeyHookPort for Win32KeyHook {
    fn start(&self, on_flags: Callback) {
        start_impl(self, on_flags);
    }

    fn stop(&self) {
        stop_impl(self);
    }
}

/// Best-effort install: never returns `Err`, never panics — a spawn failure
/// simply leaves no chain (degrades to focus+TTL validity, Python parity:
/// the hook thread failing must not raise into the session).
#[cfg(windows)]
fn start_impl(hook: &Win32KeyHook, on_flags: Callback) {
    let mut run = lock(&hook.run);
    if let Some(existing) = run.as_ref() {
        if !existing.handle.is_finished() {
            return; // ONE chain max — a second `start` is a silent no-op.
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let thread_id = Arc::new(Mutex::new(None));
    let (done_tx, done_rx) = channel();
    let spawned = std::thread::Builder::new()
        .name("wl-ll-keyhook".to_owned())
        .spawn({
            let stop_for_loop = Arc::clone(&stop);
            let thread_id_for_loop = Arc::clone(&thread_id);
            move || hook_loop(stop_for_loop, thread_id_for_loop, on_flags, done_tx)
        });
    let Ok(handle) = spawned else {
        return;
    };
    *run = Some(Run {
        stop,
        thread_id,
        done: done_rx,
        handle,
    });
}

#[cfg(not(windows))]
fn start_impl(_hook: &Win32KeyHook, _on_flags: Callback) {}

/// Idempotent stop (a5 §3): `take()` means a second call — or a call with
/// no chain — performs ZERO operations beyond returning. The wake-up is
/// `PostThreadMessageW(WM_QUIT)` exactly like Python L224-231 (its failure
/// is swallowed into the bounded wait below, never surfaced as a panic).
#[cfg(windows)]
fn stop_impl(hook: &Win32KeyHook) {
    let Some(run) = lock(&hook.run).take() else {
        return;
    };
    run.stop.store(true, Ordering::SeqCst);
    if let Some(thread_id) = *lock(&run.thread_id) {
        // SAFETY: posting a private `WM_QUIT` to OUR hook thread's queue —
        // no pointer crosses the boundary; failure only skips the wake-up.
        unsafe {
            PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
        }
    }
    // std has no timed join: the completion channel IS the bounded 2 s join —
    // on timeout the handle is dropped (detached) rather than blocking the
    // caller forever (Python `thread.join(timeout=2.0)` parity).
    if run.done.recv_timeout(STOP_DEADLINE).is_ok() {
        let _ = run.handle.join();
    }
}

#[cfg(not(windows))]
fn stop_impl(_hook: &Win32KeyHook) {}

/// The hook thread body: install → `GetMessageW` pump → unhook (finally),
/// then free the callback — in that exact order (a5 §6.1).
#[cfg(windows)]
fn hook_loop(
    stop: Arc<AtomicBool>,
    thread_id: Arc<Mutex<Option<u32>>>,
    on_flags: Callback,
    done: Sender<()>,
) {
    let _done = DoneSignal(done); // signals completion even if the loop panics
    KEY_CALLBACK.with(|slot| *slot.borrow_mut() = Some(on_flags));
    run_message_loop(&stop, &thread_id);
    // FREED only AFTER the unhook attempt — the ctypes `_hook_proc` GC rule
    // (focus_guard.py keeps `self._hook_proc` alive for exactly that long).
    KEY_CALLBACK.with(|slot| *slot.borrow_mut() = None);
}

/// `SetWindowsHookExW` → `GetMessageW` loop → `UnhookWindowsHookEx`
/// (focus_guard.py L257-274). A failed install returns silently (degrade to
/// focus+TTL — Python logs and lets the session continue); `GetMessageW <= 0`
/// means `WM_QUIT` or an error, both of which end the loop honestly.
#[cfg(windows)]
fn run_message_loop(stop: &AtomicBool, thread_id: &Mutex<Option<u32>>) {
    // SAFETY: `hook_proc` has the exact `HOOKPROC` ABI; NULL module/thread
    // installs the documented thread-local `WH_KEYBOARD_LL` chain, which the
    // OS invokes only on THIS thread's message loop.
    unsafe {
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), ptr::null_mut(), 0);
        if hook.is_null() {
            return;
        }
        *lock(thread_id) = Some(GetCurrentThreadId());
        let mut message = Msg::empty();
        while !stop.load(Ordering::SeqCst) {
            // SAFETY: `message` is the FULL Win32 `MSG` (48/32 bytes — an
            // undersized buffer here would be a memory-safety bug, the exact
            // issue Python's struct guards against); NULL hwnd = any window.
            if GetMessageW(&mut message, ptr::null_mut(), 0, 0) <= 0 {
                break; // 0 = WM_QUIT (our stop), -1 = error — both end it
            }
        }
        // finally: unhook EXACTLY once, on every loop exit path.
        UnhookWindowsHookEx(hook);
    }
}

/// The `extern "system"` edge (a5 §6.1): read the raw flags for
/// `HC_ACTION`, dispatch, and ALWAYS return `CallNextHookEx` — the chain is
/// never swallowed or reordered, and no panic may cross this boundary.
#[cfg(windows)]
extern "system" fn hook_proc(code: i32, w_param: usize, l_param: isize) -> isize {
    // The callback itself guards its own panics; this outer `catch_unwind`
    // exists purely so NOTHING can unwind across the `extern "system"`
    // boundary (undefined behavior) — Python logs at debug (L253-254); the
    // verdict is dropped here BY DESIGN, then the chain always continues.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if code != HC_ACTION {
            return;
        }
        // SAFETY: for HC_ACTION the OS guarantees `l_param` points at a
        // complete `KBDLLHOOKSTRUCT`; the read stays inside this call and
        // the guarded dispatch copies only the `flags` word.
        let info = unsafe { &*(l_param as *const KbdHookInfo) };
        KEY_CALLBACK.with(|slot| {
            // `try_borrow`: a reentrant borrow must degrade to a skipped
            // event, never a panic into the OS chain.
            if let Ok(slot) = slot.try_borrow() {
                if let Some(callback) = slot.as_ref() {
                    callback(info.flags);
                }
            }
        });
    }));
    // SAFETY: passing the OS's own arguments straight through (NULL hook is
    // documented as "use the current thread's chain").
    unsafe { CallNextHookEx(ptr::null_mut(), code, w_param, l_param) }
}

// --- per-thread callback storage (never a process-global) -----------------
#[cfg(windows)]
thread_local! {
    static KEY_CALLBACK: RefCell<Option<Callback>> = const { RefCell::new(None) };
}

/// RAII completion signal — fires when the hook thread ends (panic
/// included), which is what keeps `stop()`'s wait bounded on the happy path.
#[cfg(windows)]
struct DoneSignal(Sender<()>);

#[cfg(windows)]
impl Drop for DoneSignal {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// `Mutex` access without a single `unwrap`: a poisoned guard still holds
/// valid state (the `quota_gate` recovery pattern).
#[cfg(windows)]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `KBDLLHOOKSTRUCT` — the SDK layout transcribed field for field
/// (`ULONG_PTR dwExtraInfo` last; 24 bytes x64 / 20 bytes x86).
#[cfg(windows)]
#[repr(C)]
struct KbdHookInfo {
    vk_code: u32,
    scan_code: u32,
    flags: u32,
    time: u32,
    dw_extra_info: usize,
}

/// `POINT` — Win32 `LONG` is `i32` ON x64 TOO (Python's `c_long` is 4 bytes
/// on Windows; a naive port using `i64` here silently corrupts `MSG`, a5 §6.1).
#[cfg(windows)]
#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

/// The FULL Win32 `MSG` (a5 §6.1: an undersized buffer passed to
/// `GetMessageW` is a memory-safety bug — hence this struct exists at all).
#[cfg(windows)]
#[repr(C)]
struct Msg {
    hwnd: *mut c_void,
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
    fn SetWindowsHookExW(
        id_hook: i32,
        hook_proc: Option<extern "system" fn(i32, usize, isize) -> isize>,
        module: *mut c_void,
        thread_id: u32,
    ) -> HookHandle;
    fn CallNextHookEx(hook: HookHandle, code: i32, w_param: usize, l_param: isize) -> isize;
    fn UnhookWindowsHookEx(hook: HookHandle) -> i32;
    fn GetMessageW(message: *mut Msg, window: *mut c_void, filter_min: u32, filter_max: u32)
        -> i32;
    fn PostThreadMessageW(thread_id: u32, message: u32, w_param: usize, l_param: isize) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
}

// --- compile-time ABI / parity guards (a5 §9): no OS call, checked on build
// `KBDLLHOOKSTRUCT`: 4 × DWORD + `ULONG_PTR` = 24 bytes x64 / 20 bytes x86.
#[cfg(all(windows, target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<KbdHookInfo>() == 24);
#[cfg(all(windows, target_pointer_width = "32"))]
const _: () = assert!(std::mem::size_of::<KbdHookInfo>() == 20);
// x64 `MSG`: hwnd(8) + message(4)+pad + wParam(8) + lParam(8) + time(4) +
// POINT(8) + lPrivate(4) = 48; x86: 4×6 + POINT(8) + 4 = 32 (SDK order).
#[cfg(all(windows, target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<Msg>() == 48);
#[cfg(all(windows, target_pointer_width = "32"))]
const _: () = assert!(std::mem::size_of::<Msg>() == 32);
