//! `FocusGuard` — foreground-window identity + span invalidation (plan
//! rust-rewrite-phase18-injection, a5 §5) — the pure mirror of
//! `focus_guard.py`.
//!
//! WHY it exists: every emission must land in the SAME window it was aimed
//! at (D4), and any REAL user keystroke invalidates Polish spans (D3 — the
//! target document changed under us). Both seams are INJECTED: the
//! foreground reader is `Option<F>` (a `WH_KEYBOARD_LL` chain is
//! `Option<Arc<dyn KeyHookPort>>`), so `wl-app` holds ZERO OS calls — Win32
//! and X11 implementations live in the adapter crates.
//!
//! Locked asymmetry (a5 §8.1 — do not "unify"): `check()` FAILS OPEN —
//! unobservable focus (no seam, seam panic, unknown right now) never blocks
//! typing, it degrades to TTL-only validity with ONE `PLATFORM_REQUIRED`
//! note; `unchanged()` FAILS CLOSED — only a measurable equal foreground is
//! proof, so replace-paste falls back to insert when focus is unknown.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, Once, Weak};

use crate::error::FocusLostError;
use crate::ports::focus::{ForegroundPort, KeyHookPort, WindowToken};

pub use crate::ports::injection::LLKHF_INJECTED;

/// focus_guard.py L37-38 — logged EXACTLY once when this platform offers no
/// low-level key hook (non-Windows): span validity then rests on focus + TTL
/// only (A6 s4.2 fallback). Verbatim text — names no window, no app.
pub const HOOK_NOTE: &str = "WhisperLive: no low-level key hook on this platform \
    (PLATFORM_REQUIRED); Polish spans rely on focus + TTL validity only (A6 s4.2 fallback).";
/// focus_guard.py L39-40 — logged EXACTLY once when the foreground seam
/// errors/panics: the guard degrades to TTL-only span validity instead of
/// ever blocking emission. Verbatim text.
pub const SEAM_NOTE: &str = "WhisperLive: foreground-window identity unavailable \
    (PLATFORM_REQUIRED); focus guard degrades to TTL-only span validity.";
/// focus_guard.py L199 (`logger.exception`) — the invalidation callback
/// failed; caught, never re-raised into the OS hook chain (a5 §8.3).
const CALLBACK_NOTE: &str = "Span invalidation callback failed";

/// The span-invalidation callback (Python `on_key`): invoked at most once
/// per REAL key event; a panic inside it is caught and noted, never allowed
/// to unwind into a hook chain (unwinding across `extern "system"` is UB).
pub type KeyCallback = Arc<dyn Fn() + Send + Sync>;
/// The ONE-shot note sink: `wl-app` cannot take the `log` crate (manifest
/// guard binding), so "log once" parity arrives as an injected callback the
/// composition root wires to its logger; `None` drops notes honestly.
pub type NoteSink = Arc<dyn Fn(&str) + Send + Sync>;

/// Per-session focus identity + span-invalidation hook (A6 s4.3/s4.2).
///
/// Shared between the actor thread and the hook thread as `Arc<Self>` (the
/// Python object graph's implicit sharing) — the hook callback captures a
/// [`Weak`] so the guard and the chain can never form a reference cycle:
/// dropping the last `Arc` drops the hook port with it.
pub struct FocusGuard<F: ForegroundPort> {
    foreground: Option<F>,
    /// The window captured on the FIRST observable emission (A6 s4.3);
    /// `None` = not yet baselined. Mutex (not `&mut`) because the hook
    /// thread may consult identity concurrently with the actor.
    target: Mutex<Option<WindowToken>>,
    /// Back-reference for the hook callback (`Weak` ⇒ no cycle; created in
    /// `new()` right after the `Arc` exists).
    this: Mutex<Weak<Self>>,
    seam_note_logged: Once,
    hook_note_logged: Once,
    on_key: Option<KeyCallback>,
    /// The chain is `Send + Sync`-bounded (auto traits on the FIELD, never
    /// on the port trait — `KeyHookPort` stays exactly a5 §3): the guard is
    /// shared across the actor and hook threads, so every field must be.
    key_hook: Option<Arc<dyn KeyHookPort + Send + Sync>>,
    note: Option<NoteSink>,
}

impl<F: ForegroundPort> FocusGuard<F> {
    /// Build the shared guard. `foreground: None` means this OS offers no
    /// seam (degrade honestly); `key_hook: None` means no chain
    /// (`HOOK_NOTE` once, a5 §5); `note: None` drops notes (embedders with
    /// no logger).
    pub fn new(
        foreground: Option<F>,
        on_key: Option<KeyCallback>,
        key_hook: Option<Arc<dyn KeyHookPort + Send + Sync>>,
        note: Option<NoteSink>,
    ) -> Arc<Self> {
        let guard = Arc::new(Self {
            foreground,
            target: Mutex::new(None),
            this: Mutex::new(Weak::new()),
            seam_note_logged: Once::new(),
            hook_note_logged: Once::new(),
            on_key,
            key_hook,
            note,
        });
        *Self::lock(&guard.this) = Arc::downgrade(&guard);
        guard
    }

    /// `check()` (focus_guard.py L140-158) — run BEFORE EVERY emission.
    ///
    /// Fail-open contract: no seam, a panicking seam, or an unknown
    /// foreground (`None`/`0`) all return `Ok` — typing is never blocked on
    /// unobservable focus. The first observable value BECOMES the target;
    /// a later different value is [`FocusLostError`] with Python's verbatim
    /// message (the caller retains the emission — actor slice). Focus
    /// flapping back to the target is `Ok` again: no sticky failure.
    pub fn check(&self) -> Result<(), FocusLostError> {
        let Some(current) = self.current_known() else {
            return Ok(());
        };
        let mut target = Self::lock(&self.target);
        match *target {
            None => {
                *target = Some(current);
                Ok(())
            }
            Some(baseline) if baseline == current => Ok(()),
            Some(_) => Err(FocusLostError),
        }
    }

    /// `unchanged()` (L160-172) — the proof predicate for replace-experimental
    /// polish (A6 s4.5). FAIL-CLOSED: no seam, unknown foreground, or no
    /// baseline yet-with-unknown → `false` (unknown focus is NEVER proof);
    /// the first observable value baselines and IS proof, matching Python
    /// exactly (polish falls back to safe-insert on `false`).
    pub fn unchanged(&self) -> bool {
        let Some(current) = self.current_known() else {
            return false;
        };
        let mut target = Self::lock(&self.target);
        match *target {
            None => {
                *target = Some(current);
                true
            }
            Some(baseline) => baseline == current,
        }
    }

    /// `reset_target()` (L174-176): forget the target at session start —
    /// the next `check()`/`unchanged()` re-baselines on its first
    /// observable value.
    pub fn reset_target(&self) {
        *Self::lock(&self.target) = None;
    }

    /// `notify_key_event(injected)` (L189-200) — the filter + dispatch the
    /// hook proc feeds. Returns whether the invalidation FIRED (the testable
    /// seam): injected keys (our own `SendInput` output carries
    /// [`LLKHF_INJECTED`]) return `false` with the callback untouched; real
    /// keys return `true` and fire `on_key`, whose panic/err is CAUGHT and
    /// noted — it never unwinds into the OS hook chain. `on_key == None` is
    /// a safe no-op that still reports `true` (a real key did happen).
    pub fn notify_key_event(&self, injected: bool) -> bool {
        if injected {
            return false;
        }
        if let Some(on_key) = &self.on_key {
            let fired = catch_unwind(AssertUnwindSafe(|| on_key()));
            if fired.is_err() {
                self.emit(CALLBACK_NOTE);
            }
        }
        true
    }

    /// `start_key_hook()` (L202-215): delegate to the injected chain —
    /// `key_hook: None` logs [`HOOK_NOTE`] EXACTLY once and returns (the
    /// documented non-Windows no-op; span validity rests on focus + TTL).
    /// The installed callback captures only a [`Weak`], upgrading per event
    /// to reach [`FocusGuard::notify_key_event`] — no reference cycle, one
    /// shared guard between actor and hook threads.
    pub fn start_key_hook(&self)
    where
        F: Send + Sync + 'static,
    {
        let Some(hook) = self.key_hook.clone() else {
            self.hook_note_logged.call_once(|| self.emit(HOOK_NOTE));
            return;
        };
        let weak = Self::lock(&self.this).clone();
        hook.start(Box::new(move |flags| {
            if let Some(guard) = weak.upgrade() {
                guard.notify_key_event(flags & LLKHF_INJECTED != 0);
            }
        }));
    }

    /// `stop_key_hook()` (L217-232): idempotent by construction — calling
    /// it twice, or without ever starting, performs zero clipboard/hook
    /// operations beyond the port's own bounded, never-panicking `stop()`.
    pub fn stop_key_hook(&self) {
        if let Some(hook) = &self.key_hook {
            hook.stop();
        }
    }

    /// `_safe_current()` (L178-186): the seam is CALLED only when one
    /// exists (`None` seam never notes — it is a documented non-Windows
    /// no-op, not a failure); a panicking seam degrades to `None` with ONE
    /// [`SEAM_NOTE`] (`PLATFORM_REQUIRED`). `Some(0)` is Python's explicit
    /// "no window / unobservable right now" (`current in (None, 0)`) — an
    /// unknown value, never a baseline and never proof.
    fn current_known(&self) -> Option<WindowToken> {
        let seam = self.foreground.as_ref()?;
        let observed = catch_unwind(AssertUnwindSafe(|| seam.foreground())).unwrap_or_else(|_| {
            self.seam_note_logged.call_once(|| self.emit(SEAM_NOTE));
            None
        });
        match observed {
            Some(0) | None => None,
            Some(token) => Some(token),
        }
    }

    /// Drop-free `Mutex` access: lock poisoning is TOTAL (no `unwrap`) —
    /// the guarded state is a plain token/weak, so a poisoned guard still
    /// holds valid data (the `quota_gate` recovery pattern).
    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The ONE emission channel for the parity note texts — never a
    /// transcript, never a window title, never clipboard content.
    fn emit(&self, message: &str) {
        if let Some(note) = &self.note {
            note(message);
        }
    }
}
