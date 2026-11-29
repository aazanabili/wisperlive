//! Phase 18 — fake-only focus-guard tests (plan rust-rewrite-phase18-injection,
//! a5 §5), the 1:1 mirror of `test_focus_guard.FocusIdentityTests` /
//! `ProofUnchangedTests` / `KeyHookFilterTests`.
//!
//! OS-DISCIPLINE GUARANTEE: both seams are injected fakes —
//! [`ScriptedForeground`] (never `GetForegroundWindow` / `XGetWindowProperty`)
//! and [`RecordingKeyHook`] (never `SetWindowsHookExW`, never a real
//! `WH_KEYBOARD_LL` chain). This binary cannot observe or type into the real
//! desktop (a5 §9: the FFI entry points are private to their adapter crates).
//!
//! The locked asymmetry under test (a5 §8.1 — must NEVER be "unified"):
//! `check()` FAILS OPEN (unobservable focus never blocks typing) while
//! `unchanged()` FAILS CLOSED (only a measurable equal foreground is proof).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use wl_app::error::FocusLostError;
use wl_app::injection::focus_guard::{
    FocusGuard, KeyCallback, NoteSink, HOOK_NOTE, LLKHF_INJECTED, SEAM_NOTE,
};
use wl_app::ports::{ForegroundPort, KeyHookPort, WindowToken};

/// The installed flag pump a `WH_KEYBOARD_LL` hook would feed — captured by
/// the test so the raw-flags filtering is provable without an OS chain.
type FlagPump = Box<dyn Fn(u32) + Send + Sync>;
/// The one-shot note sink (`wl-app` carries no logger — an injected callback).
type SharedNotes = Arc<Mutex<Vec<String>>>;
/// The invalidation-call counter shared by the test and its callback.
type SharedCounter = Arc<AtomicUsize>;

/// A scripted foreground seam: each call returns the queued value and the
/// queue HOLDS its last value afterwards (the `SeamDouble(111, 222)` Python
/// double keeps returning `222` once exhausted). `always_fails` makes every
/// call panic, exercising `focus_guard.py::_safe_current`'s degrade path.
struct ScriptedForeground {
    state: Mutex<ScriptedState>,
}

struct ScriptedState {
    queue: Vec<Option<WindowToken>>,
    cursor: usize,
    always_fails: bool,
}

impl ScriptedForeground {
    fn new(queue: Vec<Option<WindowToken>>) -> Self {
        Self {
            state: Mutex::new(ScriptedState {
                queue,
                cursor: 0,
                always_fails: false,
            }),
        }
    }

    /// Make every subsequent `foreground()` call panic (never an OS error).
    fn fail_from_now_on(&self) {
        self.state.lock().expect("scripted seam state").always_fails = true;
    }
}

impl ForegroundPort for ScriptedForeground {
    fn foreground(&self) -> Option<WindowToken> {
        // Read under the lock, PANIC outside it: a poisoned fake mutex would
        // hide the very degradation path this fake exists to exercise.
        let (value, always_fails) = {
            let mut state = self.state.lock().expect("scripted seam state");
            let value = state.queue.get(state.cursor).copied().unwrap_or(None);
            if state.cursor + 1 < state.queue.len() {
                state.cursor += 1;
            }
            (value, state.always_fails)
        };
        if always_fails {
            panic!("synthetic foreground seam failure (fake; never an OS call)");
        }
        value
    }
}

/// A fake key-hook chain: records how many times the guard delegated
/// `start`/`stop`, remembers whether ONE chain was ever installed (the port
/// contract "idempotent while a chain is live", a5 §3 / §8.3), and hands the
/// raw-flags pump back once so the `LLKHF_INJECTED` filter is testable.
#[derive(Default)]
struct RecordingKeyHook {
    start_calls: AtomicUsize,
    chains_installed: AtomicUsize,
    stop_calls: AtomicUsize,
    chain: Mutex<Option<FlagPump>>,
}

impl RecordingKeyHook {
    fn start_calls(&self) -> usize {
        self.start_calls.load(Ordering::SeqCst)
    }

    fn chains_installed(&self) -> usize {
        self.chains_installed.load(Ordering::SeqCst)
    }

    fn stop_calls(&self) -> usize {
        self.stop_calls.load(Ordering::SeqCst)
    }

    /// Take the captured pump (one-shot) so the test can feed raw flags.
    fn pump(&self) -> Option<FlagPump> {
        self.chain.lock().expect("fake hook state").take()
    }
}

impl KeyHookPort for RecordingKeyHook {
    fn start(&self, on_flags: FlagPump) {
        self.start_calls.fetch_add(1, Ordering::SeqCst);
        // Port contract: a second start() while a chain is live is a no-op —
        // there is exactly ONE hook per process (a5 §8.3).
        let mut chain = self.chain.lock().expect("fake hook state");
        if chain.is_none() {
            *chain = Some(on_flags);
            self.chains_installed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn stop(&self) {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        *self.chain.lock().expect("fake hook state") = None;
    }
}

/// A recording note sink plus its shared buffer — proves "logged EXACTLY
/// once" without any logger, transcript, or window/process name.
fn recording_notes() -> (SharedNotes, NoteSink) {
    let notes: SharedNotes = Arc::new(Mutex::new(Vec::new()));
    let sink: NoteSink = {
        let notes = Arc::clone(&notes);
        Arc::new(move |message: &str| notes.lock().expect("note sink").push(message.to_owned()))
    };
    (notes, sink)
}

/// A counting invalidation callback (`on_key`), never the real one.
fn counting_callback(counter: &SharedCounter) -> KeyCallback {
    let counter = Arc::clone(counter);
    Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })
}

// ---------------------------------------------------------------------------
// FocusIdentityTests — `check()` runs BEFORE EVERY emission and fails OPEN.
// ---------------------------------------------------------------------------

#[test]
fn the_first_observable_value_baselines_the_target_and_is_accepted() {
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![Some(111)])),
        None,
        None,
        None,
    );
    assert_eq!(
        guard.check(),
        Ok(()),
        "the first emission defines the target (A6 s4.3)"
    );
    assert_eq!(guard.check(), Ok(()), "the same window stays accepted");
    guard.reset_target();
    assert_eq!(
        guard.check(),
        Ok(()),
        "after a reset the next observable value re-baselines"
    );
}

#[test]
fn a_focus_change_returns_the_verbatim_user_safe_focus_lost_error() {
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![Some(111), Some(222)])),
        None,
        None,
        None,
    );
    assert_eq!(guard.check(), Ok(()), "111 becomes the baseline");

    let outcome = guard.check();
    assert_eq!(
        outcome,
        Err(FocusLostError),
        "222 is another window — the caller retains the emission"
    );
    assert_eq!(
        outcome
            .expect_err("focus loss must surface")
            .to_string(),
        "Typing moved to another window. Re-focus the original window to continue; nothing was lost.",
        "the Display is verbatim `focus_guard.py` L156-158 (user-safe, names no window)"
    );
}

#[test]
fn focus_flapping_back_to_the_target_is_not_a_sticky_failure() {
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![
            Some(111),
            Some(222),
            Some(111),
        ])),
        None,
        None,
        None,
    );
    assert_eq!(guard.check(), Ok(()), "baseline 111");
    assert_eq!(guard.check(), Err(FocusLostError), "222 is another window");
    assert_eq!(
        guard.check(),
        Ok(()),
        "flapping back to the target clears the verdict — no sticky failure"
    );
    guard.reset_target();
    assert_eq!(
        guard.check(),
        Ok(()),
        "a session restart re-baselines on the value the seam reports"
    );
}

#[test]
fn reset_target_forgets_the_baseline_so_a_new_window_is_accepted() {
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![
            Some(111),
            Some(222),
            Some(222),
        ])),
        None,
        None,
        None,
    );
    assert_eq!(guard.check(), Ok(()));
    assert_eq!(
        guard.check(),
        Err(FocusLostError),
        "111 -> 222 is focus loss"
    );
    guard.reset_target();
    assert_eq!(
        guard.check(),
        Ok(()),
        "222 is the fresh baseline after the user re-aims the session"
    );
}

#[test]
fn unobservable_focus_never_blocks_typing_and_never_replaces_the_target() {
    // 0 and None are "unknown right now" (`focus_guard.py` L150) — they must
    // neither block nor overwrite the baseline captured on the first known
    // value, which the final 222 check proves (target is still 111).
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![
            Some(0),
            None,
            Some(111),
            Some(0),
            Some(222),
        ])),
        None,
        None,
        None,
    );
    assert_eq!(guard.check(), Ok(()), "0 is unknown, never a baseline");
    assert_eq!(guard.check(), Ok(()), "None is unknown, never a baseline");
    assert_eq!(guard.check(), Ok(()), "111 becomes the target");
    assert_eq!(
        guard.check(),
        Ok(()),
        "unknown again — typing is never blocked"
    );
    assert_eq!(
        guard.check(),
        Err(FocusLostError),
        "the target survived the unknown readings: 222 != 111"
    );
}

#[test]
fn a_panicking_seam_degrades_to_ok_and_notes_platform_required_exactly_once() {
    let (notes, note_sink) = recording_notes();
    let foreground = ScriptedForeground::new(vec![Some(111)]);
    foreground.fail_from_now_on();
    let guard = FocusGuard::new(Some(foreground), None, None, Some(note_sink));

    for _ in 0..5 {
        assert_eq!(
            guard.check(),
            Ok(()),
            "a failing seam must never block typing (PLATFORM_REQUIRED degradation)"
        );
    }

    let recorded = notes.lock().expect("notes").clone();
    assert_eq!(
        recorded,
        vec![SEAM_NOTE.to_owned()],
        "the seam note is logged EXACTLY once, not once per call"
    );
    assert!(
        SEAM_NOTE.contains("PLATFORM_REQUIRED"),
        "the note names the honest degradation (focus_guard.py L39-40)"
    );
}

// ---------------------------------------------------------------------------
// ProofUnchangedTests — `unchanged()` FAILS CLOSED: only measurable equality
// proves focus is unchanged, so replace-paste falls back to insert.
// ---------------------------------------------------------------------------

#[test]
fn no_seam_never_blocks_typing_and_is_never_proof() {
    let guard = FocusGuard::new(None::<ScriptedForeground>, None, None, None);
    assert_eq!(
        guard.check(),
        Ok(()),
        "no foreground seam at all must never block typing"
    );
    assert!(
        !guard.unchanged(),
        "an unobservable foreground is NOT proof (polish falls back to insert)"
    );
}

#[test]
fn an_equal_foreground_is_proof_and_the_first_observable_value_baselines() {
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![Some(111), Some(111)])),
        None,
        None,
        None,
    );
    assert!(
        guard.unchanged(),
        "the first observable value baselines AND is proof"
    );
    assert!(guard.unchanged(), "measurable equality is the only proof");
}

#[test]
fn a_changed_foreground_is_disproof() {
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![Some(111), Some(222)])),
        None,
        None,
        None,
    );
    assert!(guard.unchanged());
    assert!(!guard.unchanged(), "another window is disproof");
}

#[test]
fn an_unknown_foreground_is_never_proof() {
    let unknown_zero = FocusGuard::new(
        Some(ScriptedForeground::new(vec![Some(0)])),
        None,
        None,
        None,
    );
    assert!(!unknown_zero.unchanged(), "0 is unknown, never proof");

    let unknown_none = FocusGuard::new(Some(ScriptedForeground::new(vec![None])), None, None, None);
    assert!(!unknown_none.unchanged(), "None is unknown, never proof");

    // A seam that raises is equally unprovable — degrade, never invent proof.
    let failing = ScriptedForeground::new(vec![Some(111)]);
    failing.fail_from_now_on();
    let guard = FocusGuard::new(Some(failing), None, None, None);
    assert!(!guard.unchanged(), "a failing seam is not proof either");
}

// ---------------------------------------------------------------------------
// KeyHookFilterTests — our own injected output never invalidates a span.
// ---------------------------------------------------------------------------

#[test]
fn injected_key_events_never_fire_the_invalidation_callback() {
    let fired: SharedCounter = Arc::new(AtomicUsize::new(0));
    let guard = FocusGuard::new(
        None::<ScriptedForeground>,
        Some(counting_callback(&fired)),
        None,
        None,
    );
    assert!(
        !guard.notify_key_event(true),
        "our own SendInput output carries LLKHF_INJECTED and is ignored"
    );
    assert_eq!(
        fired.load(Ordering::SeqCst),
        0,
        "the callback stays untouched for injected keys"
    );
}

#[test]
fn real_user_key_events_fire_the_invalidation_callback_exactly_once() {
    let fired: SharedCounter = Arc::new(AtomicUsize::new(0));
    let guard = FocusGuard::new(
        None::<ScriptedForeground>,
        Some(counting_callback(&fired)),
        None,
        None,
    );
    assert!(guard.notify_key_event(false), "a real key reports dispatch");
    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "and invalidates the span once"
    );
}

#[test]
fn a_panicking_callback_is_caught_noted_and_never_unwinds_into_the_hook() {
    let (notes, note_sink) = recording_notes();
    let on_key: KeyCallback = Arc::new(|| panic!("synthetic invalidation-callback failure"));
    let guard = FocusGuard::new(
        None::<ScriptedForeground>,
        Some(on_key),
        None,
        Some(note_sink),
    );

    assert!(
        guard.notify_key_event(false),
        "the OS hook chain must keep flowing after a callback failure (unwinding across \
         `extern \"system\"` would be UB — a5 §8.3)"
    );
    assert!(
        !notes.lock().expect("notes").is_empty(),
        "the failure is noted, never swallowed silently"
    );
    assert!(
        !guard.notify_key_event(true),
        "the injected filter still applies first, even after a failure"
    );
}

#[test]
fn a_missing_callback_is_a_safe_noop_that_still_reports_the_verdict() {
    let guard = FocusGuard::new(None::<ScriptedForeground>, None, None, None);
    assert!(!guard.notify_key_event(true), "injected stays filtered");
    assert!(
        guard.notify_key_event(false),
        "on_key == None is a safe no-op that still reports the real key"
    );
}

#[test]
fn llkhf_injected_is_the_shipped_win32_flag_value() {
    assert_eq!(
        LLKHF_INJECTED, 0x10,
        "the filter constant is the shipped `KBDLLHOOKSTRUCT.flags` bit (focus_guard.py L35)"
    );
}

// ---------------------------------------------------------------------------
// Hook lifecycle — ONE chain, documented no-op without a platform seam.
// ---------------------------------------------------------------------------

#[test]
fn start_key_hook_without_a_chain_notes_platform_required_once_and_stop_is_a_noop() {
    let (notes, note_sink) = recording_notes();
    let guard = FocusGuard::new(None::<ScriptedForeground>, None, None, Some(note_sink));

    guard.start_key_hook();
    guard.start_key_hook();
    guard.stop_key_hook();
    guard.stop_key_hook();

    assert_eq!(
        notes.lock().expect("notes").clone(),
        vec![HOOK_NOTE.to_owned()],
        "HOOK_NOTE is logged EXACTLY once across repeated starts"
    );
    assert!(
        HOOK_NOTE.contains("PLATFORM_REQUIRED"),
        "the note names the honest degradation (focus_guard.py L37-38)"
    );
}

#[test]
fn the_installed_chain_filters_llkhf_injected_and_dispatches_real_keys() {
    let hook = Arc::new(RecordingKeyHook::default());
    let hook_port: Arc<dyn KeyHookPort + Send + Sync> = hook.clone();
    let fired: SharedCounter = Arc::new(AtomicUsize::new(0));
    let guard = FocusGuard::new(
        Some(ScriptedForeground::new(vec![Some(7)])),
        Some(counting_callback(&fired)),
        Some(hook_port),
        None,
    );

    guard.start_key_hook();
    assert_eq!(
        hook.start_calls(),
        1,
        "the guard delegates the install exactly once per call"
    );

    let pump = hook.pump().expect("the chain captured the raw-flags pump");
    pump(LLKHF_INJECTED);
    assert_eq!(
        fired.load(Ordering::SeqCst),
        0,
        "flags & LLKHF_INJECTED routes to the filter, callback untouched"
    );
    pump(0);
    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "a raw flag of 0 is a REAL user key and invalidates the span"
    );
    pump(0b0000_0011); // any non-injected bit set
    assert_eq!(
        fired.load(Ordering::SeqCst),
        2,
        "only the LLKHF_INJECTED bit filters — a bare `bool(flags)` would mute real keys"
    );
}

#[test]
fn start_and_stop_key_hook_delegate_idempotently_and_never_raise() {
    let hook = Arc::new(RecordingKeyHook::default());
    let hook_port: Arc<dyn KeyHookPort + Send + Sync> = hook.clone();
    let guard = FocusGuard::new(None::<ScriptedForeground>, None, Some(hook_port), None);

    guard.start_key_hook();
    guard.start_key_hook();
    assert_eq!(
        hook.start_calls(),
        2,
        "every call reaches the port — no hidden lifecycle state in policy"
    );
    assert_eq!(
        hook.chains_installed(),
        1,
        "exactly ONE chain lives while the hook is up (a5 §8.3)"
    );

    guard.stop_key_hook();
    guard.stop_key_hook();
    assert_eq!(
        hook.stop_calls(),
        2,
        "teardown is idempotent and never panics, even when called twice"
    );
}
