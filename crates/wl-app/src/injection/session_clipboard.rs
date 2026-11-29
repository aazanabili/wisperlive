//! The ONE session-scoped clipboard (plan rust-rewrite-phase18-injection,
//! a5 §4) — mirror of `auto_typer.SessionClipboard` L107-166 (D4 / A6 s4.4).
//!
//! WHY it exists: streaming modes BAN per-phrase restore timers — a timer
//! per phrase would fight the user's clipboard dozens of times a minute.
//! The session owns the clipboard from `open()` (save ONCE) until exactly
//! ONE `close()` at session end, whose restore uses the classic equality
//! guard so a user copy made in the meantime is never clobbered. Repeated
//! `close()` is a no-op — exactly one restore per session, ever.
//!
//! No scheduler exists in this type BY CONSTRUCTION: `put_and_paste` cannot
//! schedule a restore even by accident (the port isn't reachable here).

use std::sync::Arc;

use crate::error::InjectionError;
use crate::ports::clipboard::ClipboardPort;
use crate::ports::injection::{InjectorPort, SleeperPort};

use super::paste::{copy_with_retry, restore_if_unchanged, send_paste_dispatch};

/// Shared one-session clipboard state machine (auto_typer L117–166): four
/// explicit fields (`saved`, `last_text`, `opened`, `closed`) shared between
/// the borrowed [`SessionClipboard`] and the worker-owned [`OwnedSessionClipboard`].
#[derive(Default)]
struct SessionClipboardState {
    /// Pre-session clipboard, captured EXACTLY once at `open()` — `None`
    /// means unreadable, and `close()` then skips the restore (L160-161).
    saved: Option<String>,
    /// The last text WE put there — the equality guard's expectation.
    last_text: Option<String>,
    opened: bool,
    closed: bool,
}

impl SessionClipboardState {
    fn open(&mut self, clipboard: &dyn ClipboardPort) {
        if self.opened || self.closed {
            return;
        }
        self.saved = clipboard.read_safe();
        self.opened = true;
    }

    fn put_and_paste(
        &mut self,
        clipboard: &dyn ClipboardPort,
        injector: &dyn InjectorPort,
        sleeper: &dyn SleeperPort,
        text: &str,
    ) -> Result<(), InjectionError> {
        self.open(clipboard);
        copy_with_retry(clipboard, sleeper, text)?;
        self.last_text = Some(text.to_owned());
        send_paste_dispatch(injector)
    }

    fn copy_only(
        &mut self,
        clipboard: &dyn ClipboardPort,
        sleeper: &dyn SleeperPort,
        text: &str,
    ) -> Result<(), InjectionError> {
        if text.is_empty() {
            return Ok(());
        }
        self.open(clipboard);
        copy_with_retry(clipboard, sleeper, text)?;
        self.last_text = Some(text.to_owned());
        Ok(())
    }

    fn close(&mut self, clipboard: &dyn ClipboardPort) {
        if !self.opened || self.closed {
            return;
        }
        self.closed = true;
        let (Some(saved), Some(last)) = (self.saved.take(), self.last_text.as_deref()) else {
            return;
        };
        restore_if_unchanged(clipboard, &saved, last);
    }
}

/// Session clipboard state machine (auto_typer L117-166) over borrowed ports.
pub struct SessionClipboard<'a> {
    clipboard: &'a dyn ClipboardPort,
    injector: &'a dyn InjectorPort,
    sleeper: &'a dyn SleeperPort,
    state: SessionClipboardState,
}

impl<'a> SessionClipboard<'a> {
    /// The session takes the three ports it touches; the scheduler is
    /// deliberately NOT one of them (per-phrase timers are banned, a5 §4).
    pub fn new(
        clipboard: &'a dyn ClipboardPort,
        injector: &'a dyn InjectorPort,
        sleeper: &'a dyn SleeperPort,
    ) -> Self {
        Self {
            clipboard,
            injector,
            sleeper,
            state: SessionClipboardState::default(),
        }
    }

    /// `open()` (L123-128): save the current clipboard ONCE at session
    /// start / first use. Idempotent, and a no-op after `close()` — the
    /// scope can never silently restart.
    pub fn open(&mut self) {
        self.state.open(self.clipboard);
    }

    /// `put_and_paste` (L130-143): the Linux/X11 streaming path — open →
    /// copy-with-retry → ZERO scheduler calls → paste keystroke.
    pub fn put_and_paste(&mut self, text: &str) -> Result<(), InjectionError> {
        self.state
            .put_and_paste(self.clipboard, self.injector, self.sleeper, text)
    }

    /// `copy_only` (L145-153): copy WITHOUT pasting and WITHOUT restarting
    /// the session scope. Empty input returns before `open()` — a zero-op path.
    pub fn copy_only(&mut self, text: &str) -> Result<(), InjectionError> {
        self.state.copy_only(self.clipboard, self.sleeper, text)
    }

    /// `close()` (L155-166): restore the pre-session clipboard EXACTLY ONCE.
    pub fn close(&mut self) {
        self.state.close(self.clipboard);
    }
}

/// `Arc`-owned counterpart of [`SessionClipboard`] for [`crate::TyperActor`],
/// sharing the exact same single-session lifecycle with ZERO
/// `RestoreSchedulerPort` by construction.
pub struct OwnedSessionClipboard {
    clipboard: Arc<dyn ClipboardPort + Send + Sync>,
    injector: Arc<dyn InjectorPort + Send + Sync>,
    sleeper: Arc<dyn SleeperPort + Send + Sync>,
    state: SessionClipboardState,
}

impl OwnedSessionClipboard {
    /// Construct a session-owned clipboard over thread-safe `Arc` ports
    /// (structurally excludes any per-phrase restore timer).
    pub fn new(
        clipboard: Arc<dyn ClipboardPort + Send + Sync>,
        injector: Arc<dyn InjectorPort + Send + Sync>,
        sleeper: Arc<dyn SleeperPort + Send + Sync>,
    ) -> Self {
        Self {
            clipboard,
            injector,
            sleeper,
            state: SessionClipboardState::default(),
        }
    }

    /// Capture the pre-session clipboard once (idempotent; no-op after `close`).
    pub fn open(&mut self) {
        self.state.open(self.clipboard.as_ref());
    }

    /// Streaming paste path: open → copy-with-retry → zero restore timer → paste keystroke.
    pub fn put_and_paste(&mut self, text: &str) -> Result<(), InjectionError> {
        self.state.put_and_paste(
            self.clipboard.as_ref(),
            self.injector.as_ref(),
            self.sleeper.as_ref(),
            text,
        )
    }

    /// Copy without pasting (used on stop to preserve undelivered backlog).
    pub fn copy_only(&mut self, text: &str) -> Result<(), InjectionError> {
        self.state
            .copy_only(self.clipboard.as_ref(), self.sleeper.as_ref(), text)
    }

    /// Restore the pre-session clipboard at most once under the equality guard.
    pub fn close(&mut self) {
        self.state.close(self.clipboard.as_ref());
    }
}
