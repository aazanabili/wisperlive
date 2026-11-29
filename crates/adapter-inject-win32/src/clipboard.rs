//! Win32 clipboard adapter (a5 §6.1): `CF_UNICODETEXT` read/write through
//! hand-written FFI — the pyperclip-equivalent this workspace may use
//! without a single new dependency.
//!
//! Guard discipline mirrors `wl-protector::OutputBlob`: every system
//! resource is released EXACTLY once on every path — the open clipboard
//! closes in `Drop`, the global allocation frees in `Drop` UNLESS
//! `SetClipboardData` succeeds (ownership then TRANSFERS to the system and
//! freeing it would be a use-after-free), and the clipboard-owned read
//! handle is NEVER freed by us. No clipboard VALUE ever reaches a log line.

#[cfg(windows)]
use wl_app::injection::{CLIPBOARD_RETRY_ATTEMPTS, CLIPBOARD_RETRY_DELAY};
use wl_app::ports::clipboard::{ClipboardPort, CopyError};

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use std::slice;

/// `CF_UNICODETEXT` — the single format this adapter reads or writes
/// (pyperclip parity; the a5 §9 assertion pins the number at compile time).
#[cfg(windows)]
const CF_UNICODETEXT: u32 = 13;
/// `GMEM_MOVEABLE` — required by `SetClipboardData`'s contract.
#[cfg(windows)]
const GMEM_MOVEABLE: u32 = 0x0002;

/// The classic one-shot clipboard (stateless unit — every call is
/// open→act→close, so concurrent callers serialize inside `OpenClipboard`
/// exactly as pyperclip does).
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32Clipboard;

impl ClipboardPort for Win32Clipboard {
    fn read_safe(&self) -> Option<String> {
        read_safe_impl()
    }

    fn copy(&self, text: &str) -> Result<(), CopyError> {
        copy_impl(text)
    }
}

/// `_read_clipboard_safe` parity: NEVER errors — no open, no Unicode handle,
/// or no lock all mean `None` (unreadable ⇒ paste proceeds WITHOUT a
/// restore), and the caller never sees an exception to fight.
#[cfg(windows)]
fn read_safe_impl() -> Option<String> {
    let _open = open_clipboard()?;
    // SAFETY: the handle belongs to the clipboard (freed by the system, not
    // us); its size comes from `GlobalSize` and the lock guard keeps the
    // data alive until the `String` is fully built.
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    let size = unsafe { GlobalSize(handle) };
    if size < std::mem::size_of::<u16>() {
        return None;
    }
    let locked = unsafe { GlobalLock(handle) };
    if locked.is_null() {
        return None;
    }
    let _guard = LockedData(locked);
    // SAFETY: `size / 2` units are readable (bounded by `GlobalSize`, not by
    // a scan for NUL), alignment matches `u16` (GlobalAlloc is DWORD-aligned).
    let units = unsafe { slice::from_raw_parts(locked.cast::<u16>(), size / 2) };
    // Interior NUL truncation behaves exactly like `ctypes.wstring_at`
    // (documented parity, a5 §6.1 — not "fixed" here); lone surrogates
    // cannot exist in a Rust `String`, so lossy is the honest mapping.
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    Some(String::from_utf16_lossy(&units[..end]))
}

#[cfg(not(windows))]
fn read_safe_impl() -> Option<String> {
    None
}

/// ONE `_copy_with_retry` attempt (retry is policy): UTF-16LE + trailing
/// NUL → `GlobalAlloc` → fill under lock → open (retry ×2/50 ms) →
/// `EmptyClipboard` → `SetClipboardData`. Every failure before the final
/// success returns [`CopyError::Busy`] and frees/closes through the guards —
/// ownership transfers ONLY on success (a5 §6.1).
#[cfg(windows)]
fn copy_impl(text: &str) -> Result<(), CopyError> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    let byte_len = units.len() * std::mem::size_of::<u16>();
    // SAFETY: `byte_len` is bounded by `text.len() * 2 + 2` (no overflow at
    // realistic sizes; `GlobalAlloc` failure is a typed `Busy`, not a panic).
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) };
    if memory.is_null() {
        return Err(CopyError::Busy);
    }
    let allocation = Allocation(memory);
    {
        // SAFETY: freshly allocated, exclusively ours until (maybe) transfer.
        let locked = unsafe { GlobalLock(memory) };
        if locked.is_null() {
            return Err(CopyError::Busy);
        }
        // SAFETY: `byte_len` bytes fit the allocation; both pointers are
        // valid and non-overlapping (heap vs. our Vec); the lock guard
        // unlocks immediately after the copy.
        unsafe {
            ptr::copy_nonoverlapping(units.as_ptr().cast::<u8>(), locked.cast::<u8>(), byte_len);
            GlobalUnlock(memory);
        }
    }
    let _open = open_clipboard().ok_or(CopyError::Busy)?;
    // SAFETY: clipboard is open by the guard above on every path here.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(CopyError::Busy);
    }
    // SAFETY: format matches the buffer we built; on NULL the guards free the
    // allocation and close the clipboard; on success the SYSTEM owns `memory`
    // and `release()` disarms the free guard.
    let placed = unsafe { SetClipboardData(CF_UNICODETEXT, memory) };
    if placed.is_null() {
        return Err(CopyError::Busy);
    }
    allocation.release();
    Ok(())
}

#[cfg(not(windows))]
fn copy_impl(_text: &str) -> Result<(), CopyError> {
    Err(CopyError::Unavailable)
}

/// `_copy_with_retry`'s open half: exactly `CLIPBOARD_RETRY_ATTEMPTS` tries
/// `CLIPBOARD_RETRY_DELAY` apart (auto_typer L26-27 values, reused so the
/// numbers exist once in the workspace), then `None` → policy's busy surface.
#[cfg(windows)]
fn open_clipboard() -> Option<ClipboardGuard> {
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        // SAFETY: NULL owner attaches the clipboard to the current task —
        // the same call pyperclip makes.
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            return Some(ClipboardGuard);
        }
        if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
            std::thread::sleep(CLIPBOARD_RETRY_DELAY);
        }
    }
    None
}

/// RAII: `CloseClipboard` runs exactly once (Drop), on success AND failure.
#[cfg(windows)]
struct ClipboardGuard;

#[cfg(windows)]
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: paired with the successful `OpenClipboard` that built this
        // guard; the return value is ignored (a5: close is best-effort, and
        // failing to close here must not mask the caller's verdict).
        unsafe {
            CloseClipboard();
        }
    }
}

/// RAII: `GlobalUnlock` runs exactly once while the read lock is held
/// (early returns included), BEFORE the clipboard guard closes.
#[cfg(windows)]
struct LockedData(*mut c_void);

#[cfg(windows)]
impl Drop for LockedData {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the same handle `GlobalLock` returned, still open.
            unsafe {
                GlobalUnlock(self.0);
            }
        }
    }
}

/// RAII: `GlobalFree` runs exactly once UNLESS [`Allocation::release`]
/// disarms it after a successful `SetClipboardData` (ownership transfer).
#[cfg(windows)]
struct Allocation(*mut c_void);

#[cfg(windows)]
impl Allocation {
    fn release(mut self) {
        self.0 = ptr::null_mut();
    }
}

#[cfg(windows)]
impl Drop for Allocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: still system-owned by us (transfer never happened).
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(owner: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
    fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalLock(memory: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(memory: *mut c_void) -> i32;
    fn GlobalFree(memory: *mut c_void) -> *mut c_void;
    fn GlobalSize(memory: *mut c_void) -> usize;
}

/// Compile-time parity pins (a5 §9): the two format/flag numbers the whole
/// adapter hinges on — no OS call, checked by the compiler on every build.
#[cfg(windows)]
const _: () = assert!(CF_UNICODETEXT == 13);
#[cfg(windows)]
const _: () = assert!(GMEM_MOVEABLE == 0x0002);
