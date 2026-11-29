//! Injection policy (plan rust-rewrite-phase18-injection, a5 §4) — the pure,
//! F-free mirror of `auto_typer.py`'s primitives plus the focus guard.
//!
//! WHY this shape: [`typer_actor`] owns POLICY, ordered `emission_seq`
//! delivery, and the single `"dictation-typer"` worker thread, while the
//! platform-independent helpers here own event construction, bounded
//! batching, copy-retry/settle/restore timing, the ONE session-scoped
//! clipboard, and focus identity — all through injected ports
//! ([`crate::ports::InjectorPort`] and friends). ZERO FFI and ZERO OS
//! calls inside `wl-app`: sleeps and timers arrive as
//! [`crate::ports::SleeperPort`] / [`crate::ports::RestoreSchedulerPort`] /
//! [`typer_actor::ActorClock`] exactly like `quota_gate::Clock`, so every
//! path is deterministic under test and NOTHING here can type into the
//! user's desktop.
//!
//! Locked invariants (a5 §8): focus `check()` fails OPEN (typing is never
//! blocked on unobservable focus) while `unchanged()` fails CLOSED (proof is
//! required before a replace-paste) — that asymmetry is deliberate and must
//! never be "unified"; no clipboard value or typed phrase ever reaches a log
//! line; batches stay bounded at [`MAX_INPUT_EVENTS`]; half-sent injections
//! always surface as [`crate::error::InjectionError::PartialInject`].

use std::time::Duration;

pub mod focus_guard;
pub mod order_buffer;
pub mod paste;
pub mod session_clipboard;
pub mod span_registry;
pub mod typer_actor;
pub mod unicode;

pub use crate::ports::injection::MAX_INPUT_EVENTS;

/// `_copy_with_retry` attempts (auto_typer L26): 2 — the FIRST failure is
/// the transient "clipboard busy" condition, the second is the verdict.
pub const CLIPBOARD_RETRY_ATTEMPTS: usize = 2;
/// Delay between copy attempts (auto_typer L27, `0.05` s).
pub const CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(50);
/// Settle delay between a successful copy and the paste keystroke
/// (auto_typer L28, `0.1` s) — lets the target app observe the new clipboard.
pub const PASTE_SETTLE_DELAY: Duration = Duration::from_millis(100);
/// Delay before the ONE classic restore (auto_typer L29, `1.0` s) — the
/// target app must consume the paste before the previous clipboard returns.
pub const CLIPBOARD_RESTORE_DELAY: Duration = Duration::from_millis(1000);
