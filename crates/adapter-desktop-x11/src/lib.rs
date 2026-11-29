//! Linux/X11 & POSIX desktop lifecycle adapters (`Phase 22`): global X11 hotkey
//! via runtime `dlopen`, POSIX `flock` single-instance lock, XDG `.desktop`
//! autostart registration, and graceful fallback tray/reduced-motion adapters.

pub mod hotkey;
#[cfg(target_os = "linux")]
pub(crate) mod loader;
pub mod single_instance;
pub mod startup;
pub mod tray;

pub use hotkey::X11GlobalHotkey;
pub use single_instance::{UnixLockHandle, UnixSingleInstance};
pub use startup::XdgStartup;
pub use tray::{X11ReducedMotion, X11Tray};
