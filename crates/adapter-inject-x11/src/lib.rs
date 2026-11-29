//! X11 injection adapter (plan rust-rewrite-phase18-injection, a5 §6.2):
//! XTEST paste keystroke, `_NET_ACTIVE_WINDOW` foreground identity, and the
//! pyperclip-parity `xclip`/`xsel` clipboard.
//!
//! * Runtime `dlopen` ONLY — this crate never links `libX11`/`libXtst`, so
//!   the ubuntu CI leg needs no `-dev` packages and the windows leg builds
//!   honest stubs with zero X symbols (a5 §6.2);
//! * missing library / missing symbol / NULL display / missing binary all
//!   degrade to `None`/`Err` — never a panic, never an abort, never a fake
//!   success;
//! * `send_input_chunk` is the silent `Ok` no-op Python's
//!   `_send_input_batch` performs off-Windows (auto_typer L225) — safety
//!   comes from composition: the Linux sender is clipboard-paste, never the
//!   Unicode path (a5 §7 `default_sender`, pinned by the actor's parity test);
//! * no tests here: nothing in this crate runs during `cargo test` or
//!   `cargo clippy` (no subprocess is spawned, no library loaded).

mod clipboard;
mod foreground;
mod loader;
mod paste;

pub use clipboard::X11Clipboard;
pub use foreground::X11Foreground;
pub use paste::X11Injector;
