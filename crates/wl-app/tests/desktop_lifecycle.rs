//! Phase 22 — Application desktop lifecycle controller & port tests (`wl-app`, QA-owned).
//!
//! Uses in-memory mock fakes for all 6 outbound desktop ports:
//! `GlobalHotkeyPort`, `SingleInstancePort`, `TrayPort`,
//! `StartupRegistrationPort`, `ReducedMotionPort`, and `IndicatorPort`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use wl_app::{
    compute_position, GlobalHotkeyPort, HotkeyCallback, HotkeyController, HotkeyError,
    IndicatorController, IndicatorFrame, IndicatorPort, IndicatorPosition, ReducedMotionPort,
    SingleInstanceError, SingleInstanceGuard, SingleInstanceLockHandle, SingleInstancePort,
    StartupError, StartupFormatError, StartupRegistrationPort, TrayAction, TrayActionHandler,
    TrayDispatcher, TrayError, TrayMenuItem, TrayPort,
};

struct FakeHotkeyPort {
    controller: OnceLock<Arc<HotkeyController>>,
    events: Mutex<Vec<String>>,
    reentrant_active_reads: Mutex<Vec<Option<String>>>,
    fail_with: Mutex<Option<HotkeyError>>,
    last_callback: Mutex<Option<HotkeyCallback>>,
}

impl FakeHotkeyPort {
    fn new() -> Self {
        Self {
            controller: OnceLock::new(),
            events: Mutex::new(Vec::new()),
            reentrant_active_reads: Mutex::new(Vec::new()),
            fail_with: Mutex::new(None),
            last_callback: Mutex::new(None),
        }
    }

    fn attach_controller(&self, controller: Arc<HotkeyController>) {
        let _ = self.controller.set(controller);
    }

    fn set_failure(&self, err: Option<HotkeyError>) {
        *self.fail_with.lock().expect("fail_with lock") = err;
    }

    fn record_reentrant_active(&self) {
        if let Some(ctrl) = self.controller.get() {
            // Re-entering `active_shortcut()` from inside a port call proves
            // `HotkeyController` dropped its mutex before calling the port.
            let seen = ctrl.active_shortcut();
            self.reentrant_active_reads
                .lock()
                .expect("reads lock")
                .push(seen);
        }
    }
}

impl GlobalHotkeyPort for FakeHotkeyPort {
    fn register(&self, shortcut: &str, on_trigger: HotkeyCallback) -> Result<(), HotkeyError> {
        self.record_reentrant_active();
        self.events
            .lock()
            .expect("events lock")
            .push(format!("register:{shortcut}"));
        if let Some(err) = self.fail_with.lock().expect("fail_with lock").clone() {
            return Err(err);
        }
        *self.last_callback.lock().expect("cb lock") = Some(on_trigger);
        Ok(())
    }

    fn unregister(&self) {
        self.record_reentrant_active();
        self.events
            .lock()
            .expect("events lock")
            .push("unregister".to_owned());
        *self.last_callback.lock().expect("cb lock") = None;
    }
}

struct FakeTrayPort {
    fail_with: Mutex<Option<TrayError>>,
    captured_items: Mutex<Vec<TrayMenuItem>>,
    captured_handler: Mutex<Option<TrayActionHandler>>,
    stop_calls: AtomicUsize,
}

impl FakeTrayPort {
    fn new(fail_with: Option<TrayError>) -> Self {
        Self {
            fail_with: Mutex::new(fail_with),
            captured_items: Mutex::new(Vec::new()),
            captured_handler: Mutex::new(None),
            stop_calls: AtomicUsize::new(0),
        }
    }
}

impl TrayPort for FakeTrayPort {
    fn start(&self, items: &[TrayMenuItem], on_action: TrayActionHandler) -> Result<(), TrayError> {
        *self.captured_items.lock().expect("items lock") = items.to_vec();
        if let Some(err) = *self.fail_with.lock().expect("fail_with lock") {
            return Err(err);
        }
        *self.captured_handler.lock().expect("handler lock") = Some(on_action);
        Ok(())
    }

    fn stop(&self) {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
        *self.captured_handler.lock().expect("handler lock") = None;
    }
}

struct FakeLockHandle {
    held: Arc<AtomicBool>,
    release_calls: Arc<AtomicUsize>,
    released: bool,
}

impl SingleInstanceLockHandle for FakeLockHandle {
    fn release(&mut self) {
        if !self.released {
            self.released = true;
            self.held.store(false, Ordering::SeqCst);
            self.release_calls.fetch_add(1, Ordering::SeqCst);
        }
    }
}

struct FakeSingleInstancePort {
    held: Arc<AtomicBool>,
    release_calls: Arc<AtomicUsize>,
}

impl FakeSingleInstancePort {
    fn new() -> Self {
        Self {
            held: Arc::new(AtomicBool::new(false)),
            release_calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl SingleInstancePort for FakeSingleInstancePort {
    fn acquire(&self) -> Result<Box<dyn SingleInstanceLockHandle>, SingleInstanceError> {
        if self
            .held
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(SingleInstanceError::AlreadyRunning);
        }
        Ok(Box::new(FakeLockHandle {
            held: Arc::clone(&self.held),
            release_calls: Arc::clone(&self.release_calls),
            released: false,
        }))
    }
}

struct FakeReducedMotionPort {
    enabled: AtomicBool,
}

impl FakeReducedMotionPort {
    fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
        }
    }

    fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }
}

impl ReducedMotionPort for FakeReducedMotionPort {
    fn animations_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }
}

struct FakeIndicatorPort {
    shown_positions: Mutex<Vec<IndicatorPosition>>,
    frames: Mutex<Vec<IndicatorFrame>>,
    hide_calls: AtomicUsize,
}

impl FakeIndicatorPort {
    fn new() -> Self {
        Self {
            shown_positions: Mutex::new(Vec::new()),
            frames: Mutex::new(Vec::new()),
            hide_calls: AtomicUsize::new(0),
        }
    }
}

impl IndicatorPort for FakeIndicatorPort {
    fn show(&self, position: IndicatorPosition) {
        self.shown_positions
            .lock()
            .expect("pos lock")
            .push(position);
    }

    fn hide(&self) {
        self.hide_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn render(&self, frame: IndicatorFrame) {
        self.frames.lock().expect("frames lock").push(frame);
    }
}

struct FakeStartupPort {
    enabled: AtomicBool,
    fail_with: Mutex<Option<StartupError>>,
}

impl FakeStartupPort {
    fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            fail_with: Mutex::new(None),
        }
    }

    fn set_failure(&self, err: Option<StartupError>) {
        *self.fail_with.lock().expect("fail lock") = err;
    }
}

impl StartupRegistrationPort for FakeStartupPort {
    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), StartupError> {
        if let Some(err) = *self.fail_with.lock().expect("fail lock") {
            return Err(err);
        }
        self.enabled.store(enabled, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn hotkey_controller_applies_switches_clears_and_never_holds_lock_across_port_calls() {
    let port = Arc::new(FakeHotkeyPort::new());
    let controller = Arc::new(HotkeyController::new(
        Arc::clone(&port) as Arc<dyn GlobalHotkeyPort>
    ));
    port.attach_controller(Arc::clone(&controller));

    assert_eq!(controller.active_shortcut(), None);

    let fired = Arc::new(AtomicUsize::new(0));
    let cb1: HotkeyCallback = {
        let fired = Arc::clone(&fired);
        Arc::new(move || {
            fired.fetch_add(1, Ordering::SeqCst);
        })
    };
    controller
        .apply_shortcut("Ctrl+Space", cb1)
        .expect("first registration succeeds");
    assert_eq!(controller.active_shortcut().as_deref(), Some("Ctrl+Space"));

    if let Some(cb) = port.last_callback.lock().expect("cb lock").clone() {
        cb();
    }
    assert_eq!(fired.load(Ordering::SeqCst), 1);

    // Switching unregisters the previous shortcut first and updates active state.
    let cb2: HotkeyCallback = Arc::new(|| {});
    controller
        .apply_shortcut("Alt+F4", cb2)
        .expect("switching shortcut succeeds");
    assert_eq!(controller.active_shortcut().as_deref(), Some("Alt+F4"));

    // Failed registration clears active shortcut rather than leaving stale state.
    port.set_failure(Some(HotkeyError::AlreadyRegistered));
    let err = controller
        .apply_shortcut("Win+A", Arc::new(|| {}))
        .expect_err("simulated conflict must fail");
    assert_eq!(err, HotkeyError::AlreadyRegistered);
    assert_eq!(controller.active_shortcut(), None);

    // Every re-entrant read during unregister/register observed `None` without deadlocking.
    let reads = port
        .reentrant_active_reads
        .lock()
        .expect("reads lock")
        .clone();
    assert_eq!(reads.len(), 6);
    assert!(reads.iter().all(Option::is_none));

    let events = port.events.lock().expect("events lock").clone();
    assert_eq!(
        events,
        vec![
            "unregister",
            "register:Ctrl+Space",
            "unregister",
            "register:Alt+F4",
            "unregister",
            "register:Win+A",
        ]
    );

    port.set_failure(None);
    controller
        .apply_shortcut("Ctrl+Alt+K", Arc::new(|| {}))
        .expect("re-register succeeds");
    controller.clear();
    assert_eq!(controller.active_shortcut(), None);
    assert_eq!(
        port.events
            .lock()
            .expect("events lock")
            .last()
            .map(String::as_str),
        Some("unregister")
    );
}

#[test]
fn tray_dispatcher_disables_hide_when_unavailable_and_gates_polish_item() {
    let unavailable_port = Arc::new(FakeTrayPort::new(Some(TrayError::Unavailable)));
    let unavailable_dispatcher = TrayDispatcher::new(unavailable_port, false);

    assert!(!unavailable_dispatcher.start(true, Arc::new(|_| {})));
    assert!(!unavailable_dispatcher.is_available());
    assert!(!unavailable_dispatcher.can_hide_to_tray(true));

    // Without polish handler: PolishLastDictation must be omitted.
    let no_polish_port = Arc::new(FakeTrayPort::new(None));
    let no_polish = TrayDispatcher::new(Arc::clone(&no_polish_port) as Arc<dyn TrayPort>, false);
    assert!(no_polish.start(true, Arc::new(|_| {})));
    assert!(no_polish.is_available());
    assert!(no_polish.can_hide_to_tray(true));
    assert!(!no_polish.can_hide_to_tray(false));
    let items_no_polish = no_polish_port.captured_items.lock().expect("items").clone();
    assert!(!items_no_polish
        .iter()
        .any(|item| item.action == TrayAction::PolishLastDictation));

    // With polish handler: PolishLastDictation is emitted and dispatches cleanly.
    let polish_port = Arc::new(FakeTrayPort::new(None));
    let with_polish = TrayDispatcher::new(Arc::clone(&polish_port) as Arc<dyn TrayPort>, true);
    let polish_count = Arc::new(AtomicUsize::new(0));
    let handler: TrayActionHandler = {
        let polish_count = Arc::clone(&polish_count);
        Arc::new(move |action| {
            if action == TrayAction::PolishLastDictation {
                polish_count.fetch_add(1, Ordering::SeqCst);
            }
        })
    };
    assert!(with_polish.start(true, handler));
    let items_with_polish = polish_port.captured_items.lock().expect("items").clone();
    assert!(items_with_polish
        .iter()
        .any(|item| item.action == TrayAction::PolishLastDictation));
    let captured = polish_port
        .captured_handler
        .lock()
        .expect("handler")
        .clone()
        .expect("handler installed");
    captured(TrayAction::PolishLastDictation);
    assert_eq!(polish_count.load(Ordering::SeqCst), 1);

    with_polish.stop();
    assert!(!with_polish.is_available());
    assert!(!with_polish.can_hide_to_tray(true));
    assert_eq!(polish_port.stop_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn single_instance_guard_enforces_contention_message_and_raii_drop() {
    let port = FakeSingleInstancePort::new();
    let guard = SingleInstanceGuard::acquire(&port).expect("first acquire succeeds");
    assert!(guard.is_active());
    assert!(port.held.load(Ordering::SeqCst));

    let err = match SingleInstanceGuard::acquire(&port) {
        Ok(_) => panic!("second concurrent acquire must fail"),
        Err(err) => err,
    };
    assert_eq!(err, SingleInstanceError::AlreadyRunning);
    assert_eq!(
        err.to_string(),
        "Another instance of the application is already running."
    );

    drop(guard);
    assert_eq!(port.release_calls.load(Ordering::SeqCst), 1);
    assert!(!port.held.load(Ordering::SeqCst));

    // Explicit release is idempotent with subsequent Drop.
    let mut second = SingleInstanceGuard::acquire(&port).expect("re-acquire after drop succeeds");
    assert!(second.is_active());
    second.release();
    assert!(!second.is_active());
    assert_eq!(port.release_calls.load(Ordering::SeqCst), 2);
    drop(second);
    assert_eq!(port.release_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn indicator_controller_honors_reduced_motion_on_begin_tick_and_end() {
    let view = Arc::new(FakeIndicatorPort::new());
    let motion = Arc::new(FakeReducedMotionPort::new(false));
    let controller = IndicatorController::new(
        Arc::clone(&view) as Arc<dyn IndicatorPort>,
        Arc::clone(&motion) as Arc<dyn ReducedMotionPort>,
    );

    controller.begin(1920, 1080);
    controller.tick();
    controller.tick();
    controller.end();

    assert_eq!(
        view.shown_positions.lock().expect("pos").as_slice(),
        &[compute_position(1920, 1080)]
    );
    let static_frames = view.frames.lock().expect("frames").clone();
    assert_eq!(static_frames.len(), 3);
    assert!(static_frames
        .iter()
        .all(|frame| !frame.animated && frame.arc_start_deg == 0 && frame.arc_extent_deg == 120));
    assert_eq!(view.hide_calls.load(Ordering::SeqCst), 1);

    // Enabling motion animates frames; disabling mid-session falls back immediately.
    motion.set_enabled(true);
    controller.begin(1280, 720);
    controller.tick();
    motion.set_enabled(false);
    controller.tick();
    controller.end();

    let all_frames = view.frames.lock().expect("frames").clone();
    assert_eq!(all_frames.len(), 6);
    assert!(all_frames[3].animated);
    assert!(all_frames[4].animated);
    assert!(all_frames[4].arc_start_deg > all_frames[3].arc_start_deg);
    assert!(!all_frames[5].animated);
    assert_eq!(all_frames[5].arc_start_deg, 0);
    assert_eq!(view.hide_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn startup_registration_port_fake_preserves_state_on_error() {
    let startup = FakeStartupPort::new();
    assert!(!startup.is_enabled());

    startup.set_enabled(true).expect("enable succeeds");
    assert!(startup.is_enabled());

    startup.set_failure(Some(StartupError::Failed));
    assert_eq!(startup.set_enabled(false), Err(StartupError::Failed));
    assert!(startup.is_enabled());

    startup.set_failure(Some(StartupError::InvalidCommand(
        StartupFormatError::EmptyExecutable,
    )));
    let err = startup
        .set_enabled(false)
        .expect_err("invalid command surfaces typed error");
    assert_eq!(err.to_string(), "autostart executable path cannot be empty");

    startup.set_failure(None);
    startup.set_enabled(false).expect("disable succeeds");
    assert!(!startup.is_enabled());
}
