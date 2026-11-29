//! Win32 injection adapter (plan rust-rewrite-phase18-injection, a5 §6.1):
//! `SendInput` Unicode typing, the classic clipboard, foreground identity,
//! and the `WH_KEYBOARD_LL` invalidation chain — hand-written FFI only.
//!
//! * `enigo` / `windows` / `windows-sys` appear NOWHERE (a6 N5; the
//!   workspace manifest guard's deny-list is a hard floor);
//! * EVERY OS call is `#[cfg(windows)]` — non-Windows builds produce honest
//!   "unavailable" stubs (never a silent `Ok` pretending to type) and never
//!   touch a link line (`wl-protector` precedent);
//! * nothing here runs during `cargo test` / `cargo clippy`: there are no
//!   unit tests in this crate and the ABI guards are compile-time
//!   `size_of`/`offset_of` assertions, not calls;
//! * policy (ordering, retry, focus semantics, batch bounds) stays in
//!   `wl-app` — this crate executes exactly the slice it is handed.

mod clipboard;
mod foreground;
mod keyhook;
mod sendinput;

pub use clipboard::Win32Clipboard;
pub use foreground::Win32Foreground;
pub use keyhook::Win32KeyHook;
pub use sendinput::Win32Injector;
