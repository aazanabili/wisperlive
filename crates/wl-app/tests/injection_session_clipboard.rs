//! Phase 18 — fake-only session-clipboard tests (plan
//! rust-rewrite-phase18-injection, a5 §4 "Clipboard policy"), the mirror of
//! `test_typer_actor.SessionClipboardRestoreTests` + the lifecycle contract.
//!
//! OS-DISCIPLINE GUARANTEE: [`MemoryClipboard`] never opens a system
//! clipboard, [`RecordingSleeper`] never sleeps, and [`ScriptedInjector`]
//! never calls `SendInput` / `OpenClipboard` / `XOpenDisplay` / `xclip`. This
//! binary cannot type into the real desktop (a5 §9).
//!
//! The ONE-session invariant under test: `open()` saves ONCE, `close()`
//! restores EXACTLY ONCE behind the equality guard, and per-phrase restore
//! timers are BANNED in streaming — provable both structurally (the
//! constructor has no scheduler port) and behaviourally (no clipboard
//! re-read ever appears between two phrases).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wl_app::error::InjectionError;
use wl_app::injection::session_clipboard::SessionClipboard;
use wl_app::injection::{CLIPBOARD_RETRY_ATTEMPTS, CLIPBOARD_RETRY_DELAY};
use wl_app::ports::{ClipboardPort, CopyError, InjectorPort, SleeperPort};

/// One recorded clipboard operation — ordering is the safety property here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardOp {
    Read,
    Copy,
}

/// An in-memory clipboard fake (see `injection_paste.rs` for the classic
/// paste twin): one `Option<String>` plus an operation log, `Send + Sync` so
/// a detached restore job could share it.
#[derive(Default)]
struct MemoryClipboard {
    content: Mutex<Option<String>>,
    unreadable: AtomicBool,
    reject_writes: AtomicBool,
    copy_attempts: AtomicUsize,
    ops: Mutex<Vec<ClipboardOp>>,
}

impl MemoryClipboard {
    fn with_content(content: &str) -> Self {
        Self {
            content: Mutex::new(Some(content.to_owned())),
            ..Self::default()
        }
    }

    fn content(&self) -> Option<String> {
        self.content.lock().expect("clipboard state").clone()
    }

    /// Simulate a copy the USER made outside this code path.
    fn set_content(&self, content: &str) {
        *self.content.lock().expect("clipboard state") = Some(content.to_owned());
    }

    fn mark_unreadable(&self) {
        self.unreadable.store(true, Ordering::SeqCst);
    }

    fn reject_writes(&self) {
        self.reject_writes.store(true, Ordering::SeqCst);
    }

    fn allow_writes(&self) {
        self.reject_writes.store(false, Ordering::SeqCst);
    }

    fn copy_attempts(&self) -> usize {
        self.copy_attempts.load(Ordering::SeqCst)
    }

    fn ops(&self) -> Vec<ClipboardOp> {
        self.ops.lock().expect("clipboard state").clone()
    }

    fn op_count(&self) -> usize {
        self.ops.lock().expect("clipboard state").len()
    }
}

impl ClipboardPort for MemoryClipboard {
    fn read_safe(&self) -> Option<String> {
        self.ops
            .lock()
            .expect("clipboard state")
            .push(ClipboardOp::Read);
        if self.unreadable.load(Ordering::SeqCst) {
            return None;
        }
        self.content.lock().expect("clipboard state").clone()
    }

    fn copy(&self, text: &str) -> Result<(), CopyError> {
        self.copy_attempts.fetch_add(1, Ordering::SeqCst);
        self.ops
            .lock()
            .expect("clipboard state")
            .push(ClipboardOp::Copy);
        if self.reject_writes.load(Ordering::SeqCst) {
            return Err(CopyError::Busy);
        }
        *self.content.lock().expect("clipboard state") = Some(text.to_owned());
        Ok(())
    }
}

/// Injected `time.sleep`: records durations, returns instantly.
#[derive(Default)]
struct RecordingSleeper {
    sleeps: Mutex<Vec<Duration>>,
}

impl RecordingSleeper {
    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().expect("sleeper").clone()
    }
}

impl SleeperPort for RecordingSleeper {
    fn sleep(&self, duration: Duration) {
        self.sleeps.lock().expect("sleeper").push(duration);
    }
}

/// A fake injection sink (`X11`-shaped by default — `put_and_paste` is the
/// Linux streaming path): records paste-keystroke calls and VK chunks, and can
/// fail the send the way a missing X11 display does.
struct ScriptedInjector {
    windows: bool,
    fail_send: AtomicBool,
    chunks: Mutex<Vec<Vec<wl_app::InputEvent>>>,
    paste_keys: AtomicUsize,
}

impl ScriptedInjector {
    fn new(windows: bool) -> Self {
        Self {
            windows,
            fail_send: AtomicBool::new(false),
            chunks: Mutex::new(Vec::new()),
            paste_keys: AtomicUsize::new(0),
        }
    }

    fn fail_send(&self) {
        self.fail_send.store(true, Ordering::SeqCst);
    }

    fn chunks(&self) -> Vec<Vec<wl_app::InputEvent>> {
        self.chunks.lock().expect("injector").clone()
    }

    fn paste_key_calls(&self) -> usize {
        self.paste_keys.load(Ordering::SeqCst)
    }
}

impl InjectorPort for ScriptedInjector {
    fn send_input_chunk(&self, events: &[wl_app::InputEvent]) -> Result<(), InjectionError> {
        if self.fail_send.load(Ordering::SeqCst) {
            return Err(InjectionError::PartialInject);
        }
        self.chunks.lock().expect("injector").push(events.to_vec());
        Ok(())
    }

    fn send_paste_key(&self) -> Result<(), InjectionError> {
        self.paste_keys.fetch_add(1, Ordering::SeqCst);
        if self.fail_send.load(Ordering::SeqCst) {
            return Err(InjectionError::PasteKeyFailed);
        }
        Ok(())
    }

    fn is_windows(&self) -> bool {
        self.windows
    }
}

/// One fully-faked session environment. The fixture owns the fakes; every
/// accessor takes `&self`, so the test can observe the clipboard/injector
/// while a `SessionClipboard` borrows them.
struct SessionFixture {
    clipboard: Arc<MemoryClipboard>,
    injector: ScriptedInjector,
    sleeper: RecordingSleeper,
}

impl SessionFixture {
    fn new(pre_session_clipboard: &str) -> Self {
        Self {
            clipboard: Arc::new(MemoryClipboard::with_content(pre_session_clipboard)),
            // X11-shaped: `put_and_paste` is the Linux/streaming dispatch.
            injector: ScriptedInjector::new(false),
            sleeper: RecordingSleeper::default(),
        }
    }

    fn session(&self) -> SessionClipboard<'_> {
        SessionClipboard::new(self.clipboard.as_ref(), &self.injector, &self.sleeper)
    }
}

/// Compile-time pin (a5 §4): `SessionClipboard::new` accepts ONLY the
/// clipboard, injector, and sleeper ports. A `RestoreSchedulerPort` in that
/// list would stop compiling here — the ban on per-phrase restore timers in
/// streaming modes is enforced by the type system, not by convention.
fn accepts_exactly_three_ports<'a>(
    _constructor: fn(
        &'a dyn ClipboardPort,
        &'a dyn InjectorPort,
        &'a dyn SleeperPort,
    ) -> SessionClipboard<'a>,
) {
}

// ---------------------------------------------------------------------------
// Lifecycle: save ONCE at open, restore EXACTLY ONCE at close.
// ---------------------------------------------------------------------------

#[test]
fn open_saves_the_pre_session_clipboard_exactly_once() {
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();

    session.open();
    session.open();

    assert_eq!(
        fixture.clipboard.ops(),
        vec![ClipboardOp::Read],
        "the pre-session value is read EXACTLY once; a second open() is a no-op"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("user-before"),
        "open() only observes — it never writes"
    );
}

#[test]
fn close_restores_exactly_once_and_a_second_close_is_a_noop() {
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();
    session.open();
    session
        .copy_only("our-text")
        .expect("the session copy succeeds");
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("our-text"),
        "the phrase is on the clipboard"
    );

    session.close();
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("user-before"),
        "exactly ONE restore at session end (D4)"
    );
    let ops_after_close = fixture.clipboard.op_count();

    fixture.clipboard.set_content("USER-COPIED-AFTER-CLOSE");
    session.close();
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("USER-COPIED-AFTER-CLOSE"),
        "the repeat close must not restore anything over a later user copy"
    );
    assert_eq!(
        fixture.clipboard.op_count(),
        ops_after_close,
        "a second close() performs ZERO clipboard operations (no read, no copy)"
    );
}

#[test]
fn closing_without_any_copied_phrase_never_reads_or_writes() {
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();
    session.open();

    session.close();

    assert_eq!(
        fixture.clipboard.op_count(),
        1,
        "last_text == None: close restores NOTHING — the only op is the open() save"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("user-before"),
        "the clipboard is untouched"
    );
}

#[test]
fn closing_before_any_open_is_a_noop() {
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();

    session.close();

    assert_eq!(
        fixture.clipboard.op_count(),
        0,
        "no open() means nothing was saved, so nothing may be written"
    );
    assert_eq!(fixture.clipboard.content().as_deref(), Some("user-before"));
}

// ---------------------------------------------------------------------------
// The equality guard — a user copy made mid-session always wins.
// ---------------------------------------------------------------------------

#[test]
fn a_user_copy_during_the_session_is_never_clobbered_by_the_close() {
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();
    session.open();
    session
        .copy_only("our-phrase")
        .expect("the session copy succeeds");
    fixture.clipboard.set_content("USER-COPIED-LATER");

    session.close();

    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("USER-COPIED-LATER"),
        "the equality guard skips the restore — the user's later copy wins (G2)"
    );
}

#[test]
fn an_unreadable_clipboard_never_restores_garbage() {
    let fixture = SessionFixture::new("user-before");
    fixture.clipboard.mark_unreadable();
    let mut session = fixture.session();

    session.open();
    session
        .copy_only("phrase")
        .expect("the session copy succeeds");
    let ops_before_close = fixture.clipboard.op_count();

    session.close();

    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("phrase"),
        "saved == None: our phrase stays — nothing is restored into an unknown clipboard"
    );
    assert_eq!(
        fixture.clipboard.op_count(),
        ops_before_close,
        "close() performs NO read and NO copy when the original value was unreadable"
    );
}

// ---------------------------------------------------------------------------
// Streaming path: put_and_paste / copy_only — per-phrase timers are BANNED.
// ---------------------------------------------------------------------------

#[test]
fn per_phrase_restore_timers_are_impossible_by_construction_and_absent_in_behaviour() {
    // Structural pin (a5 §4): `SessionClipboard::new` accepts ONLY the
    // clipboard, injector, and sleeper ports — see `accepts_exactly_three_ports`.
    accepts_exactly_three_ports(SessionClipboard::new);

    // Behavioural proof: two phrases produce exactly ONE read (the open() save)
    // and ONE copy each — a restore timer fired between them would add a read
    // plus a write to the log.
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();
    session
        .put_and_paste("phrase-1")
        .expect("the first streaming phrase pastes");
    session
        .put_and_paste("phrase-2")
        .expect("the second streaming phrase pastes");

    assert_eq!(
        fixture.clipboard.ops(),
        vec![ClipboardOp::Read, ClipboardOp::Copy, ClipboardOp::Copy],
        "one session save read + one copy per phrase — NO per-phrase restore read or write"
    );
    assert_eq!(
        fixture.injector.paste_key_calls(),
        2,
        "each phrase sends exactly ONE paste keystroke"
    );
    assert!(
        fixture.injector.chunks().is_empty(),
        "the streaming path uses the platform keystroke seam, never VK events"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("phrase-2"),
        "the last phrase is what the target window pastes"
    );
}

#[test]
fn copy_only_with_empty_text_is_a_zero_op_noop() {
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();

    assert_eq!(session.copy_only(""), Ok(()));

    assert_eq!(
        fixture.clipboard.op_count(),
        0,
        "empty input never even opens the session scope"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("user-before"),
        "the clipboard is untouched"
    );
}

#[test]
fn copy_only_after_close_preserves_the_phrase_without_restarting_the_scope() {
    let fixture = SessionFixture::new("user-before");
    let mut session = fixture.session();
    session.open();
    session
        .copy_only("delivered")
        .expect("the session copy succeeds");
    session.close();
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("user-before"),
        "the single restore ran at close"
    );
    let ops_after_close = fixture.clipboard.op_count();

    session
        .copy_only("undelivered-phrase")
        .expect("the preservation copy succeeds");
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("undelivered-phrase"),
        "undelivered phrases are preserved, never silently lost (D4)"
    );

    session.close();
    assert_eq!(
        fixture.clipboard.op_count(),
        ops_after_close + 1,
        "ONE copy for the preservation; the repeat close adds zero operations"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("undelivered-phrase"),
        "the scope did NOT restart: no second restore may overwrite the preserved phrase"
    );
}

// ---------------------------------------------------------------------------
// Negative paths — exact user-safe Display strings, no keystroke before copy.
// ---------------------------------------------------------------------------

#[test]
fn a_copy_failure_leaves_the_sink_untouched_and_records_no_restore_expectation() {
    let fixture = SessionFixture::new("user-before");
    fixture.clipboard.reject_writes();
    let mut session = fixture.session();

    let outcome = session.put_and_paste("phrase");

    assert_eq!(outcome, Err(InjectionError::ClipboardBusy));
    assert_eq!(
        outcome
            .expect_err("a persistently failing copy must surface")
            .to_string(),
        "The clipboard is busy. Please try again.",
        "the Display is verbatim Python `PasteError` (auto_typer L86)"
    );
    assert_eq!(
        fixture.clipboard.copy_attempts(),
        CLIPBOARD_RETRY_ATTEMPTS,
        "exactly 2 bounded copy attempts"
    );
    assert_eq!(
        fixture.sleeper.sleeps(),
        vec![CLIPBOARD_RETRY_DELAY],
        "one 50 ms delay between the two attempts"
    );
    assert!(
        fixture.injector.paste_key_calls() == 0 && fixture.injector.chunks().is_empty(),
        "no keystroke is ever sent before a successful copy"
    );
    let ops_after_failure = fixture.clipboard.op_count();

    fixture.clipboard.allow_writes();
    session.close();
    assert_eq!(
        fixture.clipboard.op_count(),
        ops_after_failure,
        "a failed copy never becomes the restore expectation: close() reads and writes nothing"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("user-before"),
        "the clipboard kept its original value"
    );
}

#[test]
fn a_paste_keystroke_failure_still_records_the_phrase_and_restores_on_close() {
    let fixture = SessionFixture::new("user-before");
    fixture.injector.fail_send();
    let mut session = fixture.session();

    let outcome = session.put_and_paste("phrase");

    assert_eq!(outcome, Err(InjectionError::PasteKeyFailed));
    assert_eq!(
        outcome
            .expect_err("a failed keystroke must surface")
            .to_string(),
        "Could not send the paste keystroke to the active window.",
        "the Display is verbatim Python `PasteError` (auto_typer L143)"
    );
    assert_eq!(
        fixture.injector.paste_key_calls(),
        1,
        "the keystroke WAS attempted (and failed) once"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("phrase"),
        "the copy succeeded before the send, so the phrase is the restore expectation"
    );

    session.close();
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("user-before"),
        "close() restores even though the keystroke failed"
    );
}
