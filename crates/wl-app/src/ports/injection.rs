//! Keyboard-injection port (plan rust-rewrite-phase18-injection, a5 §3) —
//! the ONE seam through which the desktop is typed into.
//!
//! WHY a port: `wl-app` must contain ZERO FFI and ZERO OS calls (binding
//! "no OS call in `wl-app`"), so the Win32 `SendInput` / X11 XTEST stacks live
//! in the reserved adapter crates `adapter-inject-win32` / `adapter-inject-x11`
//! and reach policy only through these methods. Everything here is data:
//! the event triple Python's `_send_input_batch` consumes, the flag/virtual-key
//! constants captured from `auto_typer.py`, and the injected timing seams
//! (the `quota_gate::Clock` pattern — no `std::time`, no `std::thread::sleep`
//! inside policy).
//!
//! D11 by construction: an [`InputEvent`] carries no text — only codes — and
//! no port method can log a phrase (locked invariant: no transcript logging
//! anywhere in this slice).

use std::time::Duration;

use crate::error::InjectionError;

/// One `SendInput` event triple — the exact `(wVk, wScan, dwFlags)` shape
/// `auto_typer._send_input_batch` consumes. `wVk` stays `0` for Unicode
/// units (scan codes cannot emit Arabic — that is the point of this slice).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub virtual_key: u16,
    pub scan: u16,
    pub flags: u32,
}

/// `INPUT_KEYBOARD` — adapter-internal `INPUT.type` value, documented here
/// for exact parity with `auto_typer._win_input_types`.
pub const INPUT_KEYBOARD: u32 = 1;
/// `KEYEVENTF_KEYUP` (auto_typer L174).
pub const KEYEVENTF_KEYUP: u32 = 0x0002;
/// `KEYEVENTF_UNICODE` (auto_typer L175).
pub const KEYEVENTF_UNICODE: u32 = 0x0004;
/// `VK_SHIFT` (auto_typer L176).
pub const VK_SHIFT: u16 = 0x10;
/// `VK_CONTROL` — Ctrl for the paste keystroke (auto_typer `_send_paste_keystroke`).
pub const VK_CONTROL: u16 = 0x11;
/// `VK_LEFT` (auto_typer L177).
pub const VK_LEFT: u16 = 0x25;
/// `VK_V` — the `v` half of the paste keystroke.
pub const VK_V: u16 = 0x56;
/// Bounded events per `SendInput` call (A6 s4.3; Python chunks at 256 too).
/// The POLICY splits; the adapter must never chunk on its own.
pub const MAX_INPUT_EVENTS: usize = 256;
/// `LLKHF_INJECTED` — `KBDLLHOOKSTRUCT.flags` bit marking OUR OWN injected
/// keys (focus_guard.py L35). The filter constant lives with the policy so
/// `wl-app` never needs the hook ABI to reason about invalidation.
pub const LLKHF_INJECTED: u32 = 0x10;

/// Outbound keyboard injection (a5 §3).
///
/// Contract: adapters execute EXACTLY the slice they are given and never
/// reinterpret, re-chunk, or synthesize events — policy owns ordering,
/// batching, and retry (auto_typer module docstring split: "policy/ordering
/// stay in the actor").
pub trait InjectorPort {
    /// ONE bounded chunk (policy splits; adapter never chunks).
    ///
    /// `Ok(())` only when the OS accepted EVERY event of THIS chunk — a
    /// half-sent injection MUST surface as [`InjectionError::PartialInject`]
    /// (UIPI: an elevated target rejects input; the short count is reported,
    /// never silenced). Empty slice → `Ok(())` with the OS untouched
    /// (Python `_send_input_batch` early-return).
    fn send_input_chunk(&self, events: &[InputEvent]) -> Result<(), InjectionError>;

    /// `_send_paste_keystroke`: the Win32 adapter sends Ctrl+V as VK events
    /// through `SendInput`; the X11 adapter sends XTEST Ctrl+V
    /// (`linux_hotkey.send_paste` parity — the third-party `keyboard`
    /// package is banned in Rust).
    fn send_paste_key(&self) -> Result<(), InjectionError>;

    /// The captured `_IS_WINDOWS` seam (auto_typer L21): `true` when this
    /// sink emits through the Win32 keyboard path. Policy dispatches the
    /// paste keystroke and gates select-back through this value — `wl-app`
    /// itself never probes the OS, never calls `std::env::consts`, and keeps
    /// zero platform knowledge beyond this injected boolean.
    fn is_windows(&self) -> bool;
}

/// Injected `time.sleep` (Python `time.sleep`; the `quota_gate::Clock`
/// pattern). Production impl lives at the composition root; tests inject a
/// recorder that returns instantly, so policy never owns a real delay.
pub trait SleeperPort {
    fn sleep(&self, duration: Duration);
}

/// Injected `threading.Timer(delay, job).daemon = True` (a5 §3): schedule a
/// job ONCE, detached — dropping the handle must never hold the process
/// open. The job runs at most once, on another thread, with no relation to
/// the caller's stack; tests capture the job and fire it deterministically
/// (no real timers, no flaky timing).
pub trait RestoreSchedulerPort {
    fn schedule_once(&self, duration: Duration, job: Box<dyn FnOnce() + Send + 'static>);
}
