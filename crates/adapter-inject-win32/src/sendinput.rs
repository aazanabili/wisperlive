//! `SendInput` keyboard sink (a5 §6.1) — an exact ABI mirror of
//! `auto_typer._win_input_types` / `_send_input_batch`.
//!
//! The FULL `INPUT` union (mouse + hardware arms included solely so the
//! struct matches the ABI) is not decoration: an undersized `INPUT` array
//! corrupts `SendInput`, which is the bug Python's own comment warns about
//! (auto_typer L186-190). Every layout number is pinned by a compile-time
//! assertion below — zero OS calls, zero tests, checked by the compiler.

use wl_app::error::InjectionError;
#[cfg(windows)]
use wl_app::injection::unicode::paste_key_events;
#[cfg(windows)]
use wl_app::ports::injection::INPUT_KEYBOARD;
use wl_app::ports::injection::{InjectorPort, InputEvent};

/// The Win32 keyboard sink: stateless — one chunk in, one `SendInput` call
/// out, honest short-count detection. On non-Windows builds every method is
/// `Unavailable` (the adapter layer fails, never the linker).
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32Injector;

impl InjectorPort for Win32Injector {
    fn send_input_chunk(&self, events: &[InputEvent]) -> Result<(), InjectionError> {
        send_input_chunk(events)
    }

    fn send_paste_key(&self) -> Result<(), InjectionError> {
        send_paste_key()
    }

    fn is_windows(&self) -> bool {
        // The `_IS_WINDOWS` seam: true only where the `SendInput` path
        // actually exists — a non-Windows build of THIS crate is a stub, and
        // claiming otherwise would route policy into an unavailable sink.
        cfg!(windows)
    }
}

/// One bounded chunk → ONE `SendInput` call (policy has already chunked at
/// `MAX_INPUT_EVENTS`; the adapter never re-chunks). `accepted == len` is
/// the ONLY success: UIPI silently rejects input aimed at a
/// higher-integrity window, and that short count MUST surface as
/// `PartialInject` (a5 §8.5) — documented, never silenced. Empty slice →
/// `Ok` with the OS untouched (Python L225 early-return).
#[cfg(windows)]
fn send_input_chunk(events: &[InputEvent]) -> Result<(), InjectionError> {
    if events.is_empty() {
        return Ok(());
    }
    let mut inputs: Box<[abi::Input]> = events
        .iter()
        .map(|event| abi::Input {
            type_: INPUT_KEYBOARD,
            u: abi::InputUnion {
                ki: abi::KeybdInput {
                    w_vk: event.virtual_key,
                    w_scan: event.scan,
                    dw_flags: event.flags,
                    time: 0,
                    dw_extra_info: 0,
                },
            },
        })
        .collect();
    // SAFETY: `inputs` is a valid, correctly sized `[INPUT]` for the call's
    // duration (`cbSize` is `size_of::<INPUT>()`, the pinned ABI size) and
    // is not concurrently touched; `SendInput` does not retain the pointer.
    let accepted = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_mut_ptr(),
            std::mem::size_of::<abi::Input>() as i32,
        )
    };
    if accepted as usize != inputs.len() {
        return Err(InjectionError::PartialInject);
    }
    Ok(())
}

/// Non-Windows: honest unavailability (never a fake success that would let
/// policy believe keystrokes landed).
#[cfg(not(windows))]
fn send_input_chunk(_events: &[InputEvent]) -> Result<(), InjectionError> {
    Err(InjectionError::Unavailable)
}

/// `_send_paste_keystroke`'s Win32 arm (auto_typer L36-46): Ctrl+V as VK
/// events through the same `SendInput` — the third-party `keyboard` package
/// is banned in Rust, and VK-based shortcut interception is
/// layout-independent (behaviorally identical; flagged for SecOps in a5 §6.1).
#[cfg(windows)]
fn send_paste_key() -> Result<(), InjectionError> {
    send_input_chunk(&paste_key_events())
}

#[cfg(not(windows))]
fn send_paste_key() -> Result<(), InjectionError> {
    Err(InjectionError::Unavailable)
}

// Hand-written `user32!SendInput` — no `windows`/`windows-sys` crate in the
// graph (a6 N5). `cbSize` is `int`, `cInputs` is `UINT` (ABI exact).
#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn SendInput(c_inputs: u32, inputs: *mut abi::Input, cb_size: i32) -> u32;
}

/// The Win32 `INPUT` family, transcribed from `auto_typer._win_input_types`
/// (L192-212). Field names keep the Win32 spelling so a reviewer can diff
/// the struct against the SDK header line by line.
#[cfg(windows)]
mod abi {
    use std::mem::{offset_of, size_of};

    /// Plain integer payloads — `Copy` is required for `union` fields (and
    /// correct for ABI records that own nothing).
    #[derive(Clone, Copy)]
    #[repr(C)]
    pub(super) struct KeybdInput {
        pub w_vk: u16,
        pub w_scan: u16,
        pub dw_flags: u32,
        pub time: u32,
        pub dw_extra_info: usize,
    }

    #[derive(Clone, Copy)]
    #[repr(C)]
    pub(super) struct MouseInput {
        pub dx: i32,
        pub dy: i32,
        pub mouse_data: u32,
        pub dw_flags: u32,
        pub time: u32,
        pub dw_extra_info: usize,
    }

    #[derive(Clone, Copy)]
    #[repr(C)]
    pub(super) struct HardwareInput {
        pub u_msg: u32,
        pub w_param_l: u16,
        pub w_param_h: u16,
    }

    /// The union arm — present SOLELY so the `INPUT` size matches the ABI.
    #[repr(C)]
    pub(super) union InputUnion {
        pub ki: KeybdInput,
        pub mi: MouseInput,
        pub hi: HardwareInput,
    }

    #[repr(C)]
    pub(super) struct Input {
        pub type_: u32,
        pub u: InputUnion,
    }

    // --- compile-time ABI guards (a5 §9): no OS call, checked on build ----
    // x64 (windows-latest CI): KEYBDINPUT 24, MOUSEINPUT 32, union 32,
    // INPUT 40 with the union at offset 8 (4-byte type + 4-byte pad to the
    // 8-byte `ULONG_PTR` alignment).
    #[cfg(target_pointer_width = "64")]
    const _: () = {
        assert!(size_of::<KeybdInput>() == 24);
        assert!(size_of::<MouseInput>() == 32);
        assert!(size_of::<HardwareInput>() == 8);
        assert!(size_of::<InputUnion>() == 32);
        assert!(size_of::<Input>() == 40);
        assert!(offset_of!(Input, type_) == 0);
        assert!(offset_of!(Input, u) == 8);
        assert!(offset_of!(KeybdInput, dw_extra_info) == 16);
    };
    // x86: no pad (4-byte `ULONG_PTR`), so INPUT is 28 — the other number
    // Python's `ctypes.sizeof(_INPUT)` yields (a5 §6.1).
    #[cfg(target_pointer_width = "32")]
    const _: () = {
        assert!(size_of::<KeybdInput>() == 16);
        assert!(size_of::<MouseInput>() == 24);
        assert!(size_of::<HardwareInput>() == 8);
        assert!(size_of::<InputUnion>() == 24);
        assert!(size_of::<Input>() == 28);
        assert!(offset_of!(Input, type_) == 0);
        assert!(offset_of!(Input, u) == 4);
        assert!(offset_of!(KeybdInput, dw_extra_info) == 12);
    };
}
