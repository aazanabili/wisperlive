//! Phase 20 — fake-only TyperActor & SpanRegistry tests (plan
//! rust-rewrite-phase19-20), mirroring `test_typer_actor.py`.
//!
//! OS-DISCIPLINE GUARANTEE: every seam (`ForegroundPort`, `KeyHookPort`,
//! `ClipboardPort`, `InjectorPort`, `SleeperPort`) is an in-memory fake.
//! No `adapter-inject-*` crate is imported and no `SendInput`,
//! `OpenClipboard`, `XOpenDisplay`, `xclip`, or `xsel` call exists anywhere.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use wl_app::error::{FocusLostError, InjectionError};
use wl_app::injection::focus_guard::{FocusGuard, KeyCallback};
use wl_app::ports::{KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LLKHF_INJECTED, VK_LEFT, VK_SHIFT};
use wl_app::{
    ActorClock, ClipboardPort, CopyError, EmissionResult, ExitCheck, ForegroundPort, InjectorPort,
    InputEvent, KeyHookPort, OwnedSessionClipboard, SleeperPort, SpanRegistry, StatusSink,
    TyperActor, TyperActorDeps, WindowToken, FOCUS_PAUSED_MESSAGE, MAX_GAP_SUBMISSIONS,
};
use wl_domain::{EmissionKind, EmissionOut, SPAN_TTL_S};

type FlagPump = Box<dyn Fn(u32) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardOp {
    Read,
    Copy,
}

#[derive(Default)]
struct FakeClipboard {
    content: Mutex<Option<String>>,
    ops: Mutex<Vec<ClipboardOp>>,
    copied_log: Mutex<Vec<String>>,
    reject_writes: AtomicBool,
}

impl FakeClipboard {
    fn with_content(initial: &str) -> Self {
        Self {
            content: Mutex::new(Some(initial.to_owned())),
            ..Self::default()
        }
    }

    fn content(&self) -> Option<String> {
        self.content.lock().expect("clipboard state").clone()
    }

    fn ops(&self) -> Vec<ClipboardOp> {
        self.ops.lock().expect("clipboard ops").clone()
    }

    fn copied_log(&self) -> Vec<String> {
        self.copied_log.lock().expect("copied log").clone()
    }

    fn reject_writes(&self) {
        self.reject_writes.store(true, Ordering::SeqCst);
    }
}

impl ClipboardPort for FakeClipboard {
    fn read_safe(&self) -> Option<String> {
        self.ops
            .lock()
            .expect("clipboard ops")
            .push(ClipboardOp::Read);
        self.content.lock().expect("clipboard state").clone()
    }

    fn copy(&self, text: &str) -> Result<(), CopyError> {
        self.ops
            .lock()
            .expect("clipboard ops")
            .push(ClipboardOp::Copy);
        if self.reject_writes.load(Ordering::SeqCst) {
            return Err(CopyError::Busy);
        }
        *self.content.lock().expect("clipboard state") = Some(text.to_owned());
        self.copied_log
            .lock()
            .expect("copied log")
            .push(text.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct RecordingSleeper;

impl SleeperPort for RecordingSleeper {
    fn sleep(&self, _duration: Duration) {}
}

struct FakeInjector {
    windows: bool,
    fail_chunk: AtomicBool,
    fail_paste_key: AtomicBool,
    chunks: Mutex<Vec<Vec<InputEvent>>>,
    unicode_phrases: Mutex<Vec<String>>,
    paste_keys: AtomicUsize,
    on_send: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    clipboard_view: Option<Arc<FakeClipboard>>,
    pasted_phrases: Mutex<Vec<String>>,
}

impl FakeInjector {
    fn windows() -> Self {
        Self {
            windows: true,
            fail_chunk: AtomicBool::new(false),
            fail_paste_key: AtomicBool::new(false),
            chunks: Mutex::new(Vec::new()),
            unicode_phrases: Mutex::new(Vec::new()),
            paste_keys: AtomicUsize::new(0),
            on_send: Mutex::new(None),
            clipboard_view: None,
            pasted_phrases: Mutex::new(Vec::new()),
        }
    }

    fn linux(clipboard: Arc<FakeClipboard>) -> Self {
        Self {
            windows: false,
            fail_chunk: AtomicBool::new(false),
            fail_paste_key: AtomicBool::new(false),
            chunks: Mutex::new(Vec::new()),
            unicode_phrases: Mutex::new(Vec::new()),
            paste_keys: AtomicUsize::new(0),
            on_send: Mutex::new(None),
            clipboard_view: Some(clipboard),
            pasted_phrases: Mutex::new(Vec::new()),
        }
    }

    fn set_on_send(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.on_send.lock().expect("on_send lock") = Some(hook);
    }

    fn fail_chunk(&self) {
        self.fail_chunk.store(true, Ordering::SeqCst);
    }

    fn fail_paste_key(&self) {
        self.fail_paste_key.store(true, Ordering::SeqCst);
    }

    fn chunks(&self) -> Vec<Vec<InputEvent>> {
        self.chunks.lock().expect("chunks").clone()
    }

    fn unicode_phrases(&self) -> Vec<String> {
        self.unicode_phrases
            .lock()
            .expect("unicode phrases")
            .clone()
    }

    fn paste_key_calls(&self) -> usize {
        self.paste_keys.load(Ordering::SeqCst)
    }

    fn pasted_phrases(&self) -> Vec<String> {
        self.pasted_phrases.lock().expect("pasted phrases").clone()
    }
}

impl InjectorPort for FakeInjector {
    fn send_input_chunk(&self, events: &[InputEvent]) -> Result<(), InjectionError> {
        if let Some(hook) = self.on_send.lock().expect("on_send lock").clone() {
            hook();
        }
        if self.fail_chunk.load(Ordering::SeqCst) {
            return Err(InjectionError::PartialInject);
        }
        self.chunks.lock().expect("chunks").push(events.to_vec());
        let units: Vec<u16> = events
            .iter()
            .filter(|ev| ev.virtual_key == 0 && ev.flags == KEYEVENTF_UNICODE)
            .map(|ev| ev.scan)
            .collect();
        if !units.is_empty() {
            let decoded = String::from_utf16(&units).expect("valid UTF-16 pairs");
            self.unicode_phrases
                .lock()
                .expect("unicode phrases")
                .push(decoded);
        }
        Ok(())
    }

    fn send_paste_key(&self) -> Result<(), InjectionError> {
        self.paste_keys.fetch_add(1, Ordering::SeqCst);
        if self.fail_paste_key.load(Ordering::SeqCst) {
            return Err(InjectionError::PasteKeyFailed);
        }
        if let Some(clip) = &self.clipboard_view {
            if let Some(text) = clip.content() {
                self.pasted_phrases
                    .lock()
                    .expect("pasted phrases")
                    .push(text);
            }
        }
        Ok(())
    }

    fn is_windows(&self) -> bool {
        self.windows
    }
}

struct FakeForeground {
    token: AtomicI64,
    check_calls: AtomicUsize,
    on_check: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl FakeForeground {
    fn new(token: WindowToken) -> Self {
        Self {
            token: AtomicI64::new(token as i64),
            check_calls: AtomicUsize::new(0),
            on_check: Mutex::new(None),
        }
    }

    fn set_window(&self, token: WindowToken) {
        self.token.store(token as i64, Ordering::SeqCst);
    }

    fn check_calls(&self) -> usize {
        self.check_calls.load(Ordering::SeqCst)
    }

    fn set_on_check(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.on_check.lock().expect("on_check lock") = Some(hook);
    }
}

struct SharedForeground(Arc<FakeForeground>);

impl ForegroundPort for SharedForeground {
    fn foreground(&self) -> Option<WindowToken> {
        self.0.check_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(hook) = self.0.on_check.lock().expect("on_check lock").clone() {
            hook();
        }
        let val = self.0.token.load(Ordering::SeqCst);
        if val <= 0 {
            None
        } else {
            Some(val as WindowToken)
        }
    }
}

#[derive(Default)]
struct RecordingKeyHook {
    start_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    pump: Mutex<Option<FlagPump>>,
}

impl RecordingKeyHook {
    fn start_calls(&self) -> usize {
        self.start_calls.load(Ordering::SeqCst)
    }

    fn stop_calls(&self) -> usize {
        self.stop_calls.load(Ordering::SeqCst)
    }

    fn take_pump(&self) -> Option<FlagPump> {
        self.pump.lock().expect("pump lock").take()
    }
}

impl KeyHookPort for RecordingKeyHook {
    fn start(&self, on_flags: FlagPump) {
        self.start_calls.fetch_add(1, Ordering::SeqCst);
        let mut slot = self.pump.lock().expect("pump lock");
        if slot.is_none() {
            *slot = Some(on_flags);
        }
    }

    fn stop(&self) {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        *self.pump.lock().expect("pump lock") = None;
    }
}

fn emission(text: &str, seq: i64) -> EmissionOut {
    EmissionOut {
        text: text.to_owned(),
        segment_seq: seq,
        emission_seq: seq,
        kind: EmissionKind::Phrase,
        replaces_seq: -1,
        is_final: true,
        words: Vec::new(),
    }
}

fn wait_until(predicate: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for actor state");
}

struct ActorRig {
    actor: Arc<TyperActor<SharedForeground>>,
    foreground: Arc<FakeForeground>,
    hook: Arc<RecordingKeyHook>,
    clipboard: Arc<FakeClipboard>,
    injector: Arc<FakeInjector>,
    registry: Arc<SpanRegistry>,
    statuses: Arc<Mutex<Vec<String>>>,
    exiting: Arc<AtomicBool>,
    clock_epoch: Arc<AtomicI64>,
}

impl ActorRig {
    fn statuses(&self) -> Vec<String> {
        self.statuses.lock().expect("statuses").clone()
    }
}

fn build_rig(windows: bool, insertion_mode: &str, max_gap: usize) -> ActorRig {
    let clipboard = Arc::new(FakeClipboard::with_content("user-before"));
    let injector = if windows {
        Arc::new(FakeInjector::windows())
    } else {
        Arc::new(FakeInjector::linux(Arc::clone(&clipboard)))
    };
    let sleeper: Arc<dyn SleeperPort + Send + Sync> = Arc::new(RecordingSleeper);
    let registry = Arc::new(SpanRegistry::new());
    let foreground = Arc::new(FakeForeground::new(111));
    let hook = Arc::new(RecordingKeyHook::default());
    let hook_port: Arc<dyn KeyHookPort + Send + Sync> = hook.clone();
    let on_key: KeyCallback = {
        let reg = Arc::clone(&registry);
        Arc::new(move || reg.invalidate_all())
    };
    let focus_guard = FocusGuard::new(
        Some(SharedForeground(Arc::clone(&foreground))),
        Some(on_key),
        Some(hook_port),
        None,
    );

    let statuses = Arc::new(Mutex::new(Vec::new()));
    let status_sink: StatusSink = {
        let statuses = Arc::clone(&statuses);
        Arc::new(move |msg: &str| statuses.lock().expect("statuses").push(msg.to_owned()))
    };
    let exiting = Arc::new(AtomicBool::new(false));
    let exit_check: ExitCheck = {
        let exiting = Arc::clone(&exiting);
        Arc::new(move || exiting.load(Ordering::SeqCst))
    };
    let clock_epoch = Arc::new(AtomicI64::new(1_000));
    let clock: ActorClock = {
        let clock_epoch = Arc::clone(&clock_epoch);
        Arc::new(move || clock_epoch.load(Ordering::SeqCst))
    };

    let deps = TyperActorDeps::new(
        focus_guard,
        clipboard.clone(),
        injector.clone(),
        sleeper,
        Arc::clone(&registry),
        clock,
    )
    .with_insertion_mode(insertion_mode)
    .with_status(status_sink)
    .with_is_exiting(exit_check)
    .with_max_gap(max_gap)
    .with_poll_interval(Duration::from_millis(5));

    ActorRig {
        actor: Arc::new(TyperActor::new(deps)),
        foreground,
        hook,
        clipboard,
        injector,
        registry,
        statuses,
        exiting,
        clock_epoch,
    }
}

#[test]
fn lifecycle_start_and_stop_are_idempotent_and_submit_after_stop_returns_false() {
    let rig = build_rig(false, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    rig.actor.start();
    assert_eq!(rig.hook.start_calls(), 1, "key hook started once");
    assert_eq!(
        rig.clipboard.ops(),
        vec![ClipboardOp::Read],
        "clipboard open() saves once"
    );

    assert!(rig.actor.submit(emission("first", 0)));
    wait_until(|| rig.actor.typed_count() == 1);

    rig.actor.stop();
    rig.actor.stop();
    assert_eq!(rig.hook.stop_calls(), 1, "key hook stopped once");
    assert_eq!(
        rig.clipboard.ops(),
        vec![
            ClipboardOp::Read,
            ClipboardOp::Copy,
            ClipboardOp::Read,
            ClipboardOp::Copy,
        ],
        "close() restores pre-session clipboard once on stop()"
    );
    assert_eq!(rig.clipboard.content().as_deref(), Some("user-before"));
    assert!(
        !rig.actor.submit(emission("after-stop", 1)),
        "submit() after stop() must return false"
    );
}

#[test]
fn strict_emission_seq_reorders_out_of_order_2_0_1_to_0_1_2() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    assert!(rig.actor.submit(emission("two", 2)));
    assert!(rig.actor.submit(emission("zero", 0)));
    assert!(rig.actor.submit(emission("one", 1)));

    wait_until(|| rig.actor.typed_count() == 3);
    assert_eq!(rig.injector.unicode_phrases(), vec!["zero", "one", "two"]);
    assert!(rig.actor.typed_any());
    assert_eq!(rig.actor.dropped_lost(), 0);
    rig.actor.stop();
}

#[test]
fn idempotent_duplicate_replays_are_dropped_with_counter() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    assert!(rig.actor.submit(emission("a", 0)));
    assert!(rig.actor.submit(emission("b", 1)));
    wait_until(|| rig.actor.typed_count() == 2);

    assert!(rig.actor.submit(emission("a-replay", 0)));
    assert!(rig.actor.submit(emission("b-replay", 1)));
    assert!(rig.actor.submit(emission("c", 2)));

    wait_until(|| rig.actor.typed_count() == 3 && rig.actor.dropped_duplicates() == 2);
    assert_eq!(rig.injector.unicode_phrases(), vec!["a", "b", "c"]);
    assert_eq!(rig.actor.dropped_duplicates(), 2);
    rig.actor.stop();
}

#[test]
fn buffered_gap_filled_late_types_in_order_with_zero_dropped_lost() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    assert!(rig.actor.submit(emission("a", 0)));
    assert!(rig.actor.submit(emission("c", 2)));
    wait_until(|| rig.actor.typed_count() == 1);
    assert_eq!(rig.injector.unicode_phrases(), vec!["a"]);
    assert_eq!(rig.actor.retained_texts(), vec!["c"]);

    assert!(rig.actor.submit(emission("b", 1)));
    wait_until(|| rig.actor.typed_count() == 3);
    assert_eq!(rig.injector.unicode_phrases(), vec!["a", "b", "c"]);
    assert_eq!(rig.actor.dropped_lost(), 0);
    rig.actor.stop();
}

#[test]
fn persistent_gap_skips_after_max_gap_and_records_dropped_lost() {
    let rig = build_rig(true, "insert", 2);
    rig.actor.start();
    for (seq, label) in [(0, "u0"), (5, "u5"), (7, "u7"), (9, "u9")] {
        assert!(rig.actor.submit(emission(label, seq)));
    }
    wait_until(|| rig.actor.typed_count() == 2 && rig.actor.dropped_lost() == 1);
    assert_eq!(rig.injector.unicode_phrases(), vec!["u0", "u5"]);
    assert_eq!(rig.actor.dropped_lost(), 1);
    rig.actor.stop();
}

#[test]
fn abort_suppresses_with_zero_focus_check_zero_send_and_zero_span() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.abort();

    let res = rig.actor.guarded_emit(emission("aborted-text", 0));
    assert_eq!(res, Ok(EmissionResult::Suppressed));
    assert!(rig.actor.type_text("direct").is_ok());
    assert!(rig.actor.tap_back(2).is_ok());

    assert_eq!(rig.foreground.check_calls(), 0);
    assert!(rig.injector.chunks().is_empty());
    assert!(rig.registry.spans().is_empty());
    assert_eq!(rig.actor.typed_count(), 0);
}

#[test]
fn is_exiting_suppresses_guarded_emit_type_text_and_tap_back() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.exiting.store(true, Ordering::SeqCst);

    assert_eq!(
        rig.actor.guarded_emit(emission("quit-text", 0)),
        Ok(EmissionResult::Suppressed)
    );
    assert!(rig.actor.type_text("direct").is_ok());
    assert!(rig.actor.tap_back(3).is_ok());

    assert_eq!(rig.foreground.check_calls(), 0);
    assert!(rig.injector.chunks().is_empty());
    assert_eq!(rig.injector.paste_key_calls(), 0);
    assert!(rig.registry.spans().is_empty());
    assert_eq!(rig.actor.typed_count(), 0);
}

#[test]
fn reentrant_abort_inside_focus_guard_check_suppresses_without_deadlock_or_send() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    let actor_clone = Arc::clone(&rig.actor);
    rig.foreground.set_on_check(Arc::new(move || {
        actor_clone.abort();
    }));

    let res = rig.actor.guarded_emit(emission("race-text", 0));
    assert_eq!(res, Ok(EmissionResult::Suppressed));
    assert_eq!(rig.foreground.check_calls(), 1);
    assert!(rig.injector.chunks().is_empty());
    assert!(rig.registry.spans().is_empty());
    assert_eq!(rig.actor.typed_count(), 0);
}

#[test]
fn focus_change_retains_emission_notifies_and_refocus_replays_once_in_order() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();

    assert!(rig.actor.submit(emission("baseline", 0)));
    wait_until(|| rig.actor.typed_count() == 1);

    rig.foreground.set_window(222);
    assert!(rig.actor.submit(emission("kept-1", 1)));
    assert!(rig.actor.submit(emission("kept-2", 2)));
    wait_until(|| rig.actor.is_paused() && rig.actor.retained_count() == 2);

    assert_eq!(rig.injector.unicode_phrases(), vec!["baseline"]);
    assert_eq!(rig.actor.retained_texts(), vec!["kept-1", "kept-2"]);
    assert!(
        rig.statuses().iter().any(|msg| msg == FOCUS_PAUSED_MESSAGE),
        "focus pause must notify verbatim FOCUS_PAUSED_MESSAGE"
    );

    // Direct guarded_emit while focus is shifted returns Err(FocusLostError), retains, and sends nothing.
    let direct = rig.actor.guarded_emit(emission("kept-3", 3));
    assert_eq!(direct, Err(FocusLostError));
    assert_eq!(
        rig.actor.retained_texts(),
        vec!["kept-1", "kept-2", "kept-3"]
    );
    assert_eq!(rig.actor.typed_count(), 1);

    // Re-focusing replays backlog once in original order.
    rig.foreground.set_window(111);
    wait_until(|| rig.actor.typed_count() == 4 && !rig.actor.is_paused());
    assert_eq!(
        rig.injector.unicode_phrases(),
        vec!["baseline", "kept-1", "kept-2", "kept-3"]
    );
    assert!(rig.actor.retained_texts().is_empty());
    rig.actor.stop();
}

#[test]
fn injection_error_suppresses_without_span_and_surfaces_verbatim_d11_notice() {
    // Windows PartialInject
    let win_rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    win_rig.injector.fail_chunk();
    let res = win_rig.actor.guarded_emit(emission("secret-phrase-win", 0));
    assert_eq!(res, Ok(EmissionResult::Suppressed));
    assert!(win_rig.registry.spans().is_empty());
    assert_eq!(win_rig.actor.typed_count(), 0);
    let win_statuses = win_rig.statuses();
    assert_eq!(
        win_statuses,
        vec![InjectionError::PartialInject.to_string()]
    );
    assert!(!win_statuses[0].contains("secret-phrase-win"));

    // Linux ClipboardBusy
    let busy_rig = build_rig(false, "insert", MAX_GAP_SUBMISSIONS);
    busy_rig.clipboard.reject_writes();
    let res = busy_rig
        .actor
        .guarded_emit(emission("secret-phrase-busy", 0));
    assert_eq!(res, Ok(EmissionResult::Suppressed));
    assert!(busy_rig.registry.spans().is_empty());
    let busy_statuses = busy_rig.statuses();
    assert_eq!(
        busy_statuses,
        vec![InjectionError::ClipboardBusy.to_string()]
    );
    assert!(!busy_statuses[0].contains("secret-phrase-busy"));

    // Linux PasteKeyFailed
    let paste_rig = build_rig(false, "insert", MAX_GAP_SUBMISSIONS);
    paste_rig.injector.fail_paste_key();
    let res = paste_rig
        .actor
        .guarded_emit(emission("secret-phrase-paste", 0));
    assert_eq!(res, Ok(EmissionResult::Suppressed));
    assert!(paste_rig.registry.spans().is_empty());
    let paste_statuses = paste_rig.statuses();
    assert_eq!(
        paste_statuses,
        vec![InjectionError::PasteKeyFailed.to_string()]
    );
    assert!(!paste_statuses[0].contains("secret-phrase-paste"));
}

#[test]
fn successful_emit_records_span_after_send_with_utf16_and_scalar_counts() {
    let rig = build_rig(true, "replace-experimental", MAX_GAP_SUBMISSIONS);
    rig.clock_epoch.store(1_234, Ordering::SeqCst);

    // Prove TypedSpan is NOT recorded before send_input_chunk executes.
    let reg_during_send = Arc::clone(&rig.registry);
    rig.injector.set_on_send(Arc::new(move || {
        assert!(
            reg_during_send.spans().is_empty(),
            "span must only be recorded AFTER successful send"
        );
    }));

    // "مرحبا 😀": 6 BMP chars (6 UTF-16 units) + 1 astral surrogate pair (2 UTF-16 units)
    // => char_count = 8, length = 7, word_count = 2.
    let text = "مرحبا 😀";
    let res = rig.actor.guarded_emit(emission(text, 9));
    assert_eq!(res, Ok(EmissionResult::Typed));
    assert_eq!(rig.actor.typed_count(), 1);

    let spans = rig.registry.spans();
    assert_eq!(spans.len(), 1);
    let span = &spans[0];
    assert_eq!(span.emission_seq, 9);
    assert_eq!(span.char_count, 8);
    assert_eq!(span.length, 7);
    assert_eq!(span.word_count, 2);
    assert_eq!(span.start, 0);
    assert_eq!(span.insertion_mode, "replace-experimental");
    assert_eq!(span.created_at_epoch, 1_234);
    assert!(span.valid);
}

#[test]
fn platform_routing_windows_uses_keyeventf_unicode_never_clipboard() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    let text = "مرحبا 😀";
    assert!(rig.actor.submit(emission(text, 0)));
    wait_until(|| rig.actor.typed_count() == 1);

    let chunks = rig.injector.chunks();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].len(), 16, "8 UTF-16 units * (down + up)");
    for pair in chunks[0].chunks_exact(2) {
        assert_eq!(pair[0].virtual_key, 0);
        assert_eq!(pair[0].flags, KEYEVENTF_UNICODE);
        assert_eq!(pair[1].virtual_key, 0);
        assert_eq!(pair[1].flags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        assert_eq!(pair[0].scan, pair[1].scan);
    }
    assert_eq!(rig.injector.paste_key_calls(), 0);
    assert_eq!(
        rig.clipboard.ops(),
        vec![ClipboardOp::Read],
        "Windows Unicode typing never copies phrases to the clipboard"
    );
    rig.actor.stop();
}

#[test]
fn platform_routing_linux_uses_owned_session_clipboard_with_single_stop_restore() {
    // Compile-time structural pin: OwnedSessionClipboard accepts only 3 ports (no scheduler).
    type OwnedClipboardCtor = fn(
        Arc<dyn ClipboardPort + Send + Sync>,
        Arc<dyn InjectorPort + Send + Sync>,
        Arc<dyn SleeperPort + Send + Sync>,
    ) -> OwnedSessionClipboard;
    let _constructor_pin: OwnedClipboardCtor = OwnedSessionClipboard::new;

    let rig = build_rig(false, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    assert!(rig.actor.submit(emission("phrase-1", 0)));
    assert!(rig.actor.submit(emission("phrase-2", 1)));
    wait_until(|| rig.actor.typed_count() == 2);

    assert!(rig.injector.chunks().is_empty());
    assert_eq!(rig.injector.paste_key_calls(), 2);
    assert_eq!(rig.injector.pasted_phrases(), vec!["phrase-1", "phrase-2"]);
    assert_eq!(
        rig.clipboard.ops(),
        vec![ClipboardOp::Read, ClipboardOp::Copy, ClipboardOp::Copy],
        "ZERO per-phrase restore reads or writes between streaming phrases"
    );

    rig.actor.stop();
    assert_eq!(
        rig.clipboard.ops(),
        vec![
            ClipboardOp::Read,
            ClipboardOp::Copy,
            ClipboardOp::Copy,
            ClipboardOp::Read,
            ClipboardOp::Copy,
        ],
        "ONE restore on stop()"
    );
    assert_eq!(rig.clipboard.content().as_deref(), Some("user-before"));
}

#[test]
fn teardown_preservation_restores_once_then_copies_retained_backlog_when_not_exiting() {
    let rig = build_rig(false, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    assert!(rig.actor.submit(emission("delivered", 0)));
    wait_until(|| rig.actor.typed_count() == 1);

    rig.foreground.set_window(222);
    assert!(rig.actor.submit(emission("kept-1", 1)));
    assert!(rig.actor.submit(emission("kept-2", 2)));
    wait_until(|| rig.actor.is_paused() && rig.actor.retained_count() == 2);

    let paste_calls_before_stop = rig.injector.paste_key_calls();
    rig.actor.stop();

    assert_eq!(
        rig.injector.paste_key_calls(),
        paste_calls_before_stop,
        "stop() preservation uses copy_only with zero keystrokes"
    );
    assert_eq!(
        rig.clipboard.copied_log(),
        vec!["delivered", "user-before", "kept-1 kept-2"],
        "restores pre-session clipboard once, then preserves retained backlog"
    );
    assert_eq!(rig.clipboard.content().as_deref(), Some("kept-1 kept-2"));
}

#[test]
fn teardown_skips_clipboard_restore_and_copy_when_is_exiting() {
    let rig = build_rig(false, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    assert!(rig.actor.submit(emission("delivered", 0)));
    wait_until(|| rig.actor.typed_count() == 1);

    rig.foreground.set_window(222);
    assert!(rig.actor.submit(emission("kept-exiting", 1)));
    wait_until(|| rig.actor.is_paused() && rig.actor.retained_count() == 1);

    let ops_before_stop = rig.clipboard.ops().len();
    rig.exiting.store(true, Ordering::SeqCst);
    rig.actor.stop();

    assert_eq!(
        rig.clipboard.ops().len(),
        ops_before_stop,
        "is_exiting == true skips both clipboard restore and backlog copy_only"
    );
    assert_eq!(rig.clipboard.content().as_deref(), Some("delivered"));
}

#[test]
fn tap_back_sends_shift_left_on_windows_and_returns_unsupported_on_linux() {
    let win_rig = build_rig(true, "replace-experimental", MAX_GAP_SUBMISSIONS);
    assert!(win_rig.actor.tap_back(0).is_ok());
    assert!(win_rig.injector.chunks().is_empty());
    assert!(win_rig.actor.tap_back(2).is_ok());
    let chunks = win_rig.injector.chunks();
    assert_eq!(chunks.len(), 1);
    assert_eq!(
        chunks[0],
        vec![
            InputEvent {
                virtual_key: VK_SHIFT,
                scan: 0,
                flags: 0,
            },
            InputEvent {
                virtual_key: VK_LEFT,
                scan: 0,
                flags: 0,
            },
            InputEvent {
                virtual_key: VK_LEFT,
                scan: 0,
                flags: KEYEVENTF_KEYUP,
            },
            InputEvent {
                virtual_key: VK_LEFT,
                scan: 0,
                flags: 0,
            },
            InputEvent {
                virtual_key: VK_LEFT,
                scan: 0,
                flags: KEYEVENTF_KEYUP,
            },
            InputEvent {
                virtual_key: VK_SHIFT,
                scan: 0,
                flags: KEYEVENTF_KEYUP,
            },
        ]
    );

    let linux_rig = build_rig(false, "replace-experimental", MAX_GAP_SUBMISSIONS);
    let err = linux_rig
        .actor
        .tap_back(2)
        .expect_err("Linux select-back must fail closed");
    assert_eq!(err, InjectionError::SelectBackUnsupported);
    assert_eq!(
        err.to_string(),
        "Select-back replace is available on Windows only; using insert instead."
    );
}

#[test]
fn key_hook_invalidation_wiring_filters_injected_and_clears_on_real_keys() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();
    let pump = rig.hook.take_pump().expect("key hook installed pump");

    assert!(rig.actor.submit(emission("hello", 0)));
    wait_until(|| rig.actor.typed_count() == 1);
    assert!(rig.registry.latest_valid_default(1_000).is_some());

    // Injected key event (LLKHF_INJECTED) must NOT invalidate spans.
    pump(LLKHF_INJECTED);
    assert!(
        rig.registry.latest_valid_default(1_000).is_some(),
        "LLKHF_INJECTED must be ignored by FocusGuard hook wiring"
    );

    // Real user key event (flags == 0) invalidates recorded spans.
    pump(0);
    assert!(
        rig.registry.latest_valid_default(1_000).is_none(),
        "real key event must invalidate spans via on_key -> invalidate_all"
    );

    // Record another span and confirm non-injected non-zero flags invalidate too.
    assert!(rig.actor.submit(emission("world", 1)));
    wait_until(|| rig.actor.typed_count() == 2);
    assert!(rig.registry.latest_valid_default(1_000).is_some());
    pump(0b0000_0011);
    assert!(rig.registry.latest_valid(1_000, SPAN_TTL_S).is_none());

    rig.actor.stop();
}

#[test]
fn d11_hygiene_actor_registry_and_span_debug_never_leak_transcript_text() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    let secret = "classified-dictation-مرحبا-sentinel-99";
    assert_eq!(
        rig.actor.guarded_emit(emission(secret, 0)),
        Ok(EmissionResult::Typed)
    );
    let spans = rig.registry.spans();
    assert_eq!(spans.len(), 1);

    let actor_dbg = format!("{:?}", rig.actor);
    let registry_dbg = format!("{:?}", rig.registry);
    let span_dbg = format!("{:?}", spans[0]);

    for rendered in [actor_dbg, registry_dbg, span_dbg] {
        for forbidden in ["classified-dictation", "مرحبا", "sentinel-99"] {
            assert!(
                !rendered.contains(forbidden),
                "D11 leak detected (`{forbidden}` in `{rendered}`)"
            );
        }
    }
}

#[test]
fn hn_rs20_01_replay_retained_drops_stale_emissions_below_expected_on_resume() {
    let rig = build_rig(true, "insert", MAX_GAP_SUBMISSIONS);
    rig.actor.start();

    assert!(rig.actor.submit(emission("first", 0)));
    wait_until(|| rig.actor.typed_count() == 1);

    // Shift focus so seq 1 is retained and actor enters paused state (expected == 1).
    rig.foreground.set_window(222);
    assert!(rig.actor.submit(emission("queued-1", 1)));
    wait_until(|| rig.actor.is_paused() && rig.actor.retained_count() == 1);

    // While paused, stale seq 0 arrives both via submit (on_incoming -> retained)
    // and via guarded_emit (on_focus_lost -> retained).
    assert!(rig.actor.submit(emission("stale-submit-0", 0)));
    assert_eq!(
        rig.actor.guarded_emit(emission("stale-direct-0", 0)),
        Err(FocusLostError)
    );
    let checks_after_submit = rig.foreground.check_calls();
    wait_until(|| rig.foreground.check_calls() >= checks_after_submit + 2);
    assert!(rig.actor.is_paused());
    assert_eq!(
        rig.actor.dropped_duplicates(),
        0,
        "stale retained entries must only be counted when replay_retained runs on resume"
    );

    // Restoring focus triggers replay_retained(): seq < expected are dropped,
    // dropped_duplicates increments by 2, and only queued-1 is typed once.
    rig.foreground.set_window(111);
    wait_until(|| rig.actor.typed_count() == 2 && !rig.actor.is_paused());
    assert_eq!(rig.injector.unicode_phrases(), vec!["first", "queued-1"]);
    assert_eq!(rig.actor.dropped_duplicates(), 2);
    assert!(rig.actor.retained_texts().is_empty());
    assert_eq!(rig.actor.retained_count(), 0);
    rig.actor.stop();
}
