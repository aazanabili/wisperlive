//! Application lifecycle controllers for global hotkey, tray dispatch,
//! single-instance locking, and floating indicator animation (`Phase 22`).
//!
//! Lock discipline: every `MutexGuard` is dropped BEFORE calling out to
//! any outbound port or user callback.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::ports::desktop::{
    build_tray_menu, compute_position, should_hide_to_tray, GlobalHotkeyPort, HotkeyCallback,
    HotkeyError, IndicatorPort, IndicatorState, ReducedMotionPort, SingleInstanceError,
    SingleInstanceLockHandle, SingleInstancePort, TrayActionHandler, TrayPort,
};

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Coordinates exclusive global-shortcut registration with lock-free port calls.
pub struct HotkeyController {
    port: Arc<dyn GlobalHotkeyPort>,
    active: Mutex<Option<String>>,
}

impl HotkeyController {
    pub fn new(port: Arc<dyn GlobalHotkeyPort>) -> Self {
        Self {
            port,
            active: Mutex::new(None),
        }
    }

    pub fn active_shortcut(&self) -> Option<String> {
        lock_unpoison(&self.active).clone()
    }

    pub fn apply_shortcut(
        &self,
        shortcut: &str,
        on_trigger: HotkeyCallback,
    ) -> Result<(), HotkeyError> {
        {
            let mut guard = lock_unpoison(&self.active);
            *guard = None;
        }
        self.port.unregister();
        self.port.register(shortcut, on_trigger)?;
        {
            let mut guard = lock_unpoison(&self.active);
            *guard = Some(shortcut.to_owned());
        }
        Ok(())
    }

    pub fn clear(&self) {
        {
            let mut guard = lock_unpoison(&self.active);
            *guard = None;
        }
        self.port.unregister();
    }
}

/// Manages tray icon lifecycle and ensures window stays reachable if tray is absent.
pub struct TrayDispatcher {
    port: Arc<dyn TrayPort>,
    available: Mutex<bool>,
    has_polish_handler: bool,
}

impl TrayDispatcher {
    pub fn new(port: Arc<dyn TrayPort>, has_polish_handler: bool) -> Self {
        Self {
            port,
            available: Mutex::new(false),
            has_polish_handler,
        }
    }

    /// Start the tray icon if supported and return whether hide-to-tray is allowed.
    pub fn start(&self, minimize_to_tray: bool, on_action: TrayActionHandler) -> bool {
        let items = build_tray_menu(self.has_polish_handler);
        let ok = self.port.start(&items, on_action).is_ok();
        {
            let mut guard = lock_unpoison(&self.available);
            *guard = ok;
        }
        should_hide_to_tray(ok, minimize_to_tray)
    }

    pub fn is_available(&self) -> bool {
        *lock_unpoison(&self.available)
    }

    pub fn can_hide_to_tray(&self, minimize_to_tray: bool) -> bool {
        should_hide_to_tray(self.is_available(), minimize_to_tray)
    }

    pub fn stop(&self) {
        {
            let mut guard = lock_unpoison(&self.available);
            *guard = false;
        }
        self.port.stop();
    }
}

/// RAII wrapper around an OS single-instance lock handle.
pub struct SingleInstanceGuard {
    handle: Option<Box<dyn SingleInstanceLockHandle>>,
}

impl SingleInstanceGuard {
    pub fn acquire(port: &dyn SingleInstancePort) -> Result<Self, SingleInstanceError> {
        let handle = port.acquire()?;
        Ok(Self {
            handle: Some(handle),
        })
    }

    pub fn is_active(&self) -> bool {
        self.handle.is_some()
    }

    pub fn release(&mut self) {
        if let Some(mut handle) = self.handle.take() {
            handle.release();
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Coordinates indicator position, reduced-motion probe, and periodic frame renders.
pub struct IndicatorController {
    view: Arc<dyn IndicatorPort>,
    motion: Arc<dyn ReducedMotionPort>,
    state: Mutex<IndicatorState>,
}

impl IndicatorController {
    pub fn new(view: Arc<dyn IndicatorPort>, motion: Arc<dyn ReducedMotionPort>) -> Self {
        Self {
            view,
            motion,
            state: Mutex::new(IndicatorState::new()),
        }
    }

    pub fn begin(&self, screen_width: i32, screen_height: i32) {
        let anim = self.motion.animations_enabled();
        let initial = {
            let mut guard = lock_unpoison(&self.state);
            guard.reset();
            guard.step(anim)
        };
        let pos = compute_position(screen_width, screen_height);
        self.view.show(pos);
        self.view.render(initial);
    }

    pub fn tick(&self) {
        let anim = self.motion.animations_enabled();
        let frame = {
            let mut guard = lock_unpoison(&self.state);
            guard.step(anim)
        };
        self.view.render(frame);
    }

    pub fn end(&self) {
        {
            let mut guard = lock_unpoison(&self.state);
            guard.reset();
        }
        self.view.hide();
    }
}
