//! Phase 18 — fake-only classic-paste tests (plan
//! rust-rewrite-phase18-injection, a5 §4/"Clipboard policy"), the 1:1 mirror
//! of `test_auto_typer`'s eight paste cases.
//!
//! OS-DISCIPLINE GUARANTEE: [`MemoryClipboard`] never opens a system
//! clipboard, [`RecordingSleeper`] never sleeps, [`ManualScheduler`] never
//! starts a timer, and [`ScriptedInjector`] never calls `SendInput` /
//! `XOpenDisplay` / `xclip`. This binary cannot type into the real desktop
//! (a5 §9: every test constructs fakes at the injected seam).
//!
//! The invariants under test are ORDERING facts, not outcomes alone: the
//! clipboard is read first, copied BEFORE any keystroke, settled 100 ms, and
//! the ONE restore — equality-guarded — is scheduled even when the send
//! failed.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wl_app::error::InjectionError;
use wl_app::injection::paste::{paste_text, PasteDeps, SharedClipboard};
use wl_app::injection::unicode::paste_key_events;
use wl_app::injection::{
    CLIPBOARD_RESTORE_DELAY, CLIPBOARD_RETRY_ATTEMPTS, CLIPBOARD_RETRY_DELAY, PASTE_SETTLE_DELAY,
};
use wl_app::ports::{
    ClipboardPort, CopyError, InjectorPort, InputEvent, RestoreSchedulerPort, SleeperPort,
};

/// One recorded clipboard operation — ordering is the safety property here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardOp {
    Read,
    Copy,
}

/// An in-memory clipboard fake. It holds exactly one `Option<String>` and
/// records every operation so "no keystroke before a successful copy" and
/// "exactly one restore" can be asserted as ORDERING facts. It is `Send +
/// Sync` because the restore job is handed to the scheduler as a shared
/// handle (the `threading.Timer` parity).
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

/// Injected `time.sleep`: records durations and returns instantly, so the
/// retry/settle delays are asserted, never endured.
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

/// A captured `threading.Timer(...).daemon = True` job: nothing runs until
/// the test fires it, so there are no real timers and no flaky timing.
type ScheduledJob = (Duration, Box<dyn FnOnce() + Send + 'static>);

#[derive(Default)]
struct ManualScheduler {
    jobs: Mutex<Vec<ScheduledJob>>,
}

impl RestoreSchedulerPort for ManualScheduler {
    fn schedule_once(&self, duration: Duration, job: Box<dyn FnOnce() + Send + 'static>) {
        self.jobs.lock().expect("scheduler").push((duration, job));
    }
}

impl ManualScheduler {
    fn pending(&self) -> usize {
        self.jobs.lock().expect("scheduler").len()
    }

    fn delays(&self) -> Vec<Duration> {
        self.jobs
            .lock()
            .expect("scheduler")
            .iter()
            .map(|(delay, _job)| *delay)
            .collect()
    }

    fn fire_all(&self) {
        let jobs = std::mem::take(&mut *self.jobs.lock().expect("scheduler"));
        for (_delay, job) in jobs {
            job();
        }
    }
}

/// A fake injection sink: records VK chunks and paste-keystroke calls, and can
/// fail the send the way a missing X11 display or a UIPI short count does.
struct ScriptedInjector {
    windows: bool,
    fail_send: AtomicBool,
    chunks: Mutex<Vec<Vec<InputEvent>>>,
    paste_keys: AtomicUsize,
}

impl ScriptedInjector {
    fn windows_sink() -> Self {
        Self {
            windows: true,
            fail_send: AtomicBool::new(false),
            chunks: Mutex::new(Vec::new()),
            paste_keys: AtomicUsize::new(0),
        }
    }

    fn x11_sink() -> Self {
        Self {
            windows: false,
            fail_send: AtomicBool::new(false),
            chunks: Mutex::new(Vec::new()),
            paste_keys: AtomicUsize::new(0),
        }
    }

    fn fail_send(&self) {
        self.fail_send.store(true, Ordering::SeqCst);
    }

    fn chunks(&self) -> Vec<Vec<InputEvent>> {
        self.chunks.lock().expect("injector").clone()
    }

    fn paste_key_calls(&self) -> usize {
        self.paste_keys.load(Ordering::SeqCst)
    }
}

impl InjectorPort for ScriptedInjector {
    fn send_input_chunk(&self, events: &[InputEvent]) -> Result<(), InjectionError> {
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

/// One fully-faked `paste_text` environment: a pre-session clipboard value, a
/// Windows-shaped sink by default, a recording sleeper, and a manual
/// scheduler. Every accessor takes `&self`, so the test can observe the
/// fixture while `PasteDeps` borrows it.
struct PasteFixture {
    clipboard: Arc<MemoryClipboard>,
    shared: SharedClipboard,
    injector: ScriptedInjector,
    sleeper: RecordingSleeper,
    scheduler: ManualScheduler,
}

impl PasteFixture {
    fn new(initial_clipboard: &str) -> Self {
        Self::with_injector(initial_clipboard, ScriptedInjector::windows_sink())
    }

    fn new_x11(initial_clipboard: &str) -> Self {
        Self::with_injector(initial_clipboard, ScriptedInjector::x11_sink())
    }

    fn with_injector(initial_clipboard: &str, injector: ScriptedInjector) -> Self {
        let clipboard = Arc::new(MemoryClipboard::with_content(initial_clipboard));
        let shared: SharedClipboard = clipboard.clone();
        Self {
            clipboard,
            shared,
            injector,
            sleeper: RecordingSleeper::default(),
            scheduler: ManualScheduler::default(),
        }
    }

    fn deps(&self) -> PasteDeps<'_> {
        PasteDeps {
            injector: &self.injector,
            clipboard: Arc::clone(&self.shared),
            sleeper: &self.sleeper,
            scheduler: &self.scheduler,
        }
    }
}

// ---------------------------------------------------------------------------
// test_auto_typer paste cases (8/8) — pure policy, zero OS calls.
// ---------------------------------------------------------------------------

#[test]
fn clipboard_is_restored_after_the_delay_when_unchanged() {
    let fixture = PasteFixture::new("OLD");
    let deps = fixture.deps();

    paste_text(&deps, "NEW").expect("the paste succeeds");

    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("NEW"),
        "our text landed in the clipboard before the keystroke"
    );
    assert_eq!(
        fixture.sleeper.sleeps(),
        vec![PASTE_SETTLE_DELAY],
        "settle 100 ms runs between the copy and the keystroke (auto_typer L28)"
    );
    assert_eq!(
        fixture.scheduler.delays(),
        vec![CLIPBOARD_RESTORE_DELAY],
        "exactly ONE restore timer, at 1000 ms (auto_typer L29)"
    );
    assert_eq!(
        fixture.injector.chunks().len(),
        1,
        "one Ctrl+V keystroke goes out on the Windows dispatch path"
    );

    fixture.scheduler.fire_all();
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("OLD"),
        "the pre-session clipboard comes back after the delay"
    );
}

#[test]
fn a_user_copy_made_during_the_delay_is_never_clobbered() {
    let fixture = PasteFixture::new("OLD");
    let deps = fixture.deps();

    paste_text(&deps, "NEW").expect("the paste succeeds");
    fixture.clipboard.set_content("USER-COPIED-LATER");

    fixture.scheduler.fire_all();
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("USER-COPIED-LATER"),
        "the equality guard skips the restore — a user copy always wins"
    );
}

#[test]
fn a_copy_failure_raises_clipboard_busy_before_any_keystroke() {
    let fixture = PasteFixture::new("OLD");
    fixture.clipboard.reject_writes();
    let deps = fixture.deps();

    let outcome = paste_text(&deps, "NEW");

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
        "exactly 2 bounded copy attempts (auto_typer L26)"
    );
    assert_eq!(
        fixture.sleeper.sleeps(),
        vec![CLIPBOARD_RETRY_DELAY],
        "one 50 ms delay between the attempts and NO settle — no keystroke is due"
    );
    assert_eq!(
        fixture.clipboard.ops(),
        vec![ClipboardOp::Read, ClipboardOp::Copy, ClipboardOp::Copy],
        "read first, then the two copy attempts"
    );
    assert!(
        fixture.injector.chunks().is_empty() && fixture.injector.paste_key_calls() == 0,
        "no keystroke is ever sent before a successful copy (stale content is never pasted)"
    );
    assert_eq!(
        fixture.scheduler.pending(),
        0,
        "nothing was copied, so nothing is scheduled"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("OLD"),
        "the clipboard is untouched"
    );
}

#[test]
fn a_send_failure_raises_paste_key_failed_and_still_schedules_the_restore() {
    let fixture = PasteFixture::new("OLD");
    fixture.injector.fail_send();
    let deps = fixture.deps();

    let outcome = paste_text(&deps, "NEW");

    assert_eq!(outcome, Err(InjectionError::PasteKeyFailed));
    assert_eq!(
        outcome
            .expect_err("a failed keystroke must surface")
            .to_string(),
        "Could not send the paste keystroke to the active window.",
        "the Display is verbatim Python `PasteError` (auto_typer L61/L143)"
    );
    assert_eq!(
        fixture.sleeper.sleeps(),
        vec![PASTE_SETTLE_DELAY],
        "settle still ran before the attempted send"
    );
    assert_eq!(
        fixture.scheduler.pending(),
        1,
        "the restore is scheduled in the `finally` equivalent — EVEN when the send failed"
    );

    fixture.scheduler.fire_all();
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("OLD"),
        "our text is still replaced after the delay"
    );
}

#[test]
fn an_unreadable_clipboard_proceeds_without_a_restore() {
    let fixture = PasteFixture::new("OLD");
    fixture.clipboard.mark_unreadable();
    let deps = fixture.deps();

    paste_text(&deps, "NEW").expect("an unreadable clipboard never blocks the paste");

    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("NEW"),
        "the paste proceeds and degrades instead of blocking (auto_typer L52)"
    );
    assert!(
        fixture
            .clipboard
            .ops()
            .starts_with(&[ClipboardOp::Read, ClipboardOp::Copy]),
        "`read_safe` runs FIRST, then the copy — ordering is the safety property"
    );
    assert_eq!(
        fixture.scheduler.pending(),
        0,
        "saved == None schedules NO restore (nothing readable to give back)"
    );
}

#[test]
fn empty_text_is_a_full_noop() {
    let fixture = PasteFixture::new("OLD");
    let deps = fixture.deps();

    assert_eq!(paste_text(&deps, ""), Ok(()));

    assert_eq!(
        fixture.clipboard.op_count(),
        0,
        "ZERO clipboard reads or writes for empty input"
    );
    assert!(
        fixture.sleeper.sleeps().is_empty(),
        "no retry and no settle delay is spent"
    );
    assert_eq!(fixture.scheduler.pending(), 0, "no timer is scheduled");
    assert!(
        fixture.injector.chunks().is_empty() && fixture.injector.paste_key_calls() == 0,
        "the sink is never touched"
    );
    assert_eq!(
        fixture.clipboard.content().as_deref(),
        Some("OLD"),
        "the clipboard keeps its value"
    );
}

#[test]
fn the_windows_dispatch_uses_the_paste_key_events_chunk() {
    let fixture = PasteFixture::new("OLD");
    let deps = fixture.deps();

    paste_text(&deps, "NEW").expect("the paste succeeds");

    assert_eq!(
        fixture.injector.chunks(),
        vec![paste_key_events().to_vec()],
        "a Windows sink takes [CTRL↓, V↓, V↑, CTRL↑] through `send_input_chunk`"
    );
    assert_eq!(
        fixture.injector.paste_key_calls(),
        0,
        "the Windows path never uses the platform-keystroke seam"
    );
}

#[test]
fn the_x11_dispatch_calls_the_platform_paste_keystroke() {
    let fixture = PasteFixture::new_x11("OLD");
    let deps = fixture.deps();

    paste_text(&deps, "NEW").expect("the paste succeeds");

    assert_eq!(
        fixture.injector.paste_key_calls(),
        1,
        "a non-Windows sink sends exactly ONE `send_paste_key` (linux_hotkey.send_paste parity)"
    );
    assert!(
        fixture.injector.chunks().is_empty(),
        "the X11 path never builds VK events"
    );
}
