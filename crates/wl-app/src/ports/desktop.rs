//! Outbound desktop lifecycle ports (`Phase 22`): global hotkey, single instance,
//! tray menu, OS autostart registration, reduced-motion probe, and indicator view.
//!
//! Desktop adapters (`adapter-desktop-win32`, `adapter-desktop-x11`) depend ONLY
//! on `wl-app`, so pure domain parsers & constants are re-exported here.
//! All error `Display`/`Debug` strings are D11-redacted (zero file paths or secrets).

use std::fmt;
use std::sync::Arc;

pub use wl_domain::{
    build_tray_menu, compute_position, format_windows_run_command, format_xdg_desktop_entry,
    parse_win32_shortcut, parse_x11_shortcut, should_hide_to_tray, x11_grab_masks, IndicatorFrame,
    IndicatorPosition, IndicatorState, ParsedWin32Shortcut, ParsedX11Shortcut, ShortcutParseError,
    StartupFormatError, TrayAction, TrayMenuItem, INDICATOR_ARC_EXTENT_DEG,
    INDICATOR_BOTTOM_OFFSET_PX, INDICATOR_CANVAS_PX, INDICATOR_PHASE_STEP, INDICATOR_TICK_MS,
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, SPI_GETCLIENTAREAANIMATION,
    STARTUP_APP_NAME, TRAY_DISPLAY_NAME, WINDOWS_RUN_SUBKEY, X11_ALT_MASK, X11_CONTROL_MASK,
    X11_LOCK_MASK, X11_NUMLOCK_MASK, X11_SHIFT_MASK, X11_SUPER_MASK, XDG_DESKTOP_FILENAME,
};

pub type HotkeyCallback = Arc<dyn Fn() + Send + Sync>;
pub type TrayActionHandler = Arc<dyn Fn(TrayAction) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyError {
    InvalidShortcut(ShortcutParseError),
    Unavailable,
    AlreadyRegistered,
    RegistrationFailed,
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidShortcut(err) => fmt::Display::fmt(err, formatter),
            Self::Unavailable => {
                formatter.write_str("global shortcut backend is unavailable on this host")
            }
            Self::AlreadyRegistered => {
                formatter.write_str("shortcut is already registered by another application")
            }
            Self::RegistrationFailed => formatter.write_str("failed to register global shortcut"),
        }
    }
}

impl std::error::Error for HotkeyError {}

impl From<ShortcutParseError> for HotkeyError {
    fn from(value: ShortcutParseError) -> Self {
        Self::InvalidShortcut(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleInstanceError {
    AlreadyRunning,
    Io,
}

impl fmt::Display for SingleInstanceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::AlreadyRunning => "Another instance of the application is already running.",
            Self::Io => "failed to acquire application instance lock",
        })
    }
}

impl std::error::Error for SingleInstanceError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayError {
    Unavailable,
    Failed,
}

impl fmt::Display for TrayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "system tray integration is unavailable on this desktop",
            Self::Failed => "failed to initialize system tray icon",
        })
    }
}

impl std::error::Error for TrayError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupError {
    InvalidCommand(StartupFormatError),
    Unavailable,
    Failed,
}

impl fmt::Display for StartupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCommand(err) => fmt::Display::fmt(err, formatter),
            Self::Unavailable => formatter.write_str("autostart integration is unavailable"),
            Self::Failed => formatter.write_str("failed to update autostart registration"),
        }
    }
}

impl std::error::Error for StartupError {}

impl From<StartupFormatError> for StartupError {
    fn from(value: StartupFormatError) -> Self {
        Self::InvalidCommand(value)
    }
}

pub trait GlobalHotkeyPort: Send + Sync {
    fn register(&self, shortcut: &str, on_trigger: HotkeyCallback) -> Result<(), HotkeyError>;
    fn unregister(&self);
}

pub trait SingleInstanceLockHandle: Send {
    fn release(&mut self);
}

pub trait SingleInstancePort: Send + Sync {
    fn acquire(&self) -> Result<Box<dyn SingleInstanceLockHandle>, SingleInstanceError>;
}

pub trait TrayPort: Send + Sync {
    fn start(&self, items: &[TrayMenuItem], on_action: TrayActionHandler) -> Result<(), TrayError>;
    fn stop(&self);
}

pub trait StartupRegistrationPort: Send + Sync {
    fn is_enabled(&self) -> bool;
    fn set_enabled(&self, enabled: bool) -> Result<(), StartupError>;
}

pub trait ReducedMotionPort: Send + Sync {
    fn animations_enabled(&self) -> bool;
}

pub trait IndicatorPort: Send + Sync {
    fn show(&self, position: IndicatorPosition);
    fn hide(&self);
    fn render(&self, frame: IndicatorFrame);
}
