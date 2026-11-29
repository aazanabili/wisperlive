//! Foreground-window identity + low-level key hook ports (plan
//! rust-rewrite-phase18-injection, a5 §3) — the two seams `FocusGuard`
//! needs to decide whether an emission still lands where it was aimed.
//!
//! WHY ports: `focus_guard.py` injects `foreground_seam` / the hook as
//! callables; here the Win32 `GetForegroundWindow` + `WH_KEYBOARD_LL`
//! implementations live behind `adapter-inject-win32`, the X11
//! `_NET_ACTIVE_WINDOW` reader behind `adapter-inject-x11`, and `wl-app`
//! holds only the pure identity logic (no OS call in `wl-app`).

/// Opaque foreground-window identity: a Win32 `HWND` or an X11 `Window`
/// (XID) widened to `u64`. Policy treats it strictly as an opaque token —
/// `0` never reaches the guard (adapters map NULL/none to `None`), and no
/// method may resolve, title-read, or focus a window.
pub type WindowToken = u64;

/// The mockable foreground seam Python wraps at `_windows_foreground` /
/// `_x11_foreground`.
///
/// `None` means "unobservable RIGHT NOW" — no seam on this OS (Wayland-only,
/// headless, unknown), or the platform call failed. Callers DEGRADE, never
/// block: `check()` fails open and `unchanged()` fails closed on it
/// (focus_guard.py `_safe_current`, L178-186).
pub trait ForegroundPort {
    fn foreground(&self) -> Option<WindowToken>;
}

/// One `WH_KEYBOARD_LL` chain (focus_guard.py L16-20).
///
/// `on_flags` receives RAW `KBDLLHOOKSTRUCT.flags` values — the filter
/// (`LLKHF_INJECTED`) and the callback dispatch are policy, so the FFI edge
/// stays a dumb, testable flag pump.
pub trait KeyHookPort {
    /// Best-effort install: NEVER returns `Err` — a failed install degrades
    /// to TTL/focus-only span validity plus ONE `HOOK_NOTE` (Python parity).
    /// Implementations MUST be idempotent while a chain is live: there is
    /// exactly ONE hook per process (a5 §8.3), so a second `start()` while
    /// running is a no-op, never a second chain.
    fn start(&self, on_flags: Box<dyn Fn(u32) + Send + Sync>);

    /// Unhook + end the message loop. Idempotent (safe before/without
    /// `start`), bounded — a wait past 2 s detaches instead of blocking —
    /// and it must never panic into the caller (Python `stop_key_hook`).
    fn stop(&self);
}
