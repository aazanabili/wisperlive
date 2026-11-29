//! Win32 desktop lifecycle adapters (`Phase 22`): global hotkey, single-instance
//! lock, HKCU Run startup entry, reduced-motion probe, and standalone tray icon.
//!
//! Hand-written FFI only (`wl-app` inward dependency, zero external crates).

pub mod hotkey;
pub mod indicator;
pub mod single_instance;
pub mod startup;
pub mod tray;
#[cfg(windows)]
mod tray_ffi;

pub use hotkey::Win32GlobalHotkey;
pub use indicator::Win32ReducedMotion;
pub use single_instance::{Win32LockHandle, Win32SingleInstance};
pub use startup::Win32Startup;
pub use tray::Win32Tray;
