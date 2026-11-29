//! Phase 22 — Win32 desktop adapter temp-dir & pre-FFI validation tests
//! (`adapter-desktop-win32`, QA-owned).
//!
//! Safety invariants:
//! - Isolated temp subdirectory ONLY (never touches `%TEMP%\whisperlive-*.lock`
//!   directly or `%LOCALAPPDATA%\WhisperLive`).
//! - ZERO calls to `RegisterHotKey` with valid shortcuts.
//! - ZERO calls to `Win32Tray::start`.
//! - ZERO calls to `Win32Startup::is_enabled` / `set_enabled` (no HKCU\Run I/O).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use adapter_desktop_win32::{Win32GlobalHotkey, Win32SingleInstance, Win32Startup, Win32Tray};
use wl_app::{
    GlobalHotkeyPort, HotkeyCallback, HotkeyError, ShortcutParseError, SingleInstanceError,
    SingleInstancePort, StartupError, StartupFormatError,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wl-qa-win32-desktop-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn single_instance_debug_redacts_directory_and_formats_lock_path() {
    let sandbox = TempDir::new("debug-redaction");
    let secret_dir = sandbox.path.join("secret-user-subdir");
    let instance = Win32SingleInstance::in_dir(&secret_dir, "qa-test");

    assert_eq!(
        instance.lock_path(),
        secret_dir.join("whisperlive-qa-test.lock")
    );

    let dbg = format!("{instance:?}");
    assert!(dbg.contains("Win32SingleInstance"));
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("secret-user-subdir"));
    assert!(!dbg.contains("wl-qa-win32-desktop"));

    assert_eq!(format!("{:?}", Win32Tray::new()), "Win32Tray");
    assert_eq!(
        format!("{:?}", Win32GlobalHotkey::new()),
        "Win32GlobalHotkey"
    );
}

#[cfg(windows)]
#[test]
fn single_instance_lockfile_ex_enforces_exclusivity_pid_and_release_reacquire() {
    let sandbox = TempDir::new("lockfile-ex");
    let instance = Win32SingleInstance::in_dir(&sandbox.path, "qa-test");

    let first = instance
        .acquire()
        .expect("first Win32SingleInstance acquire must succeed");

    let err = instance
        .acquire()
        .err()
        .expect("second concurrent acquire must fail with AlreadyRunning");
    assert_eq!(err, SingleInstanceError::AlreadyRunning);
    assert_eq!(
        err.to_string(),
        "Another instance of the application is already running."
    );

    // Dropping the handle unlocks the LockFileEx byte range so another handle
    // can both read the written PID and immediately re-acquire the lock.
    drop(first);

    let pid_text = fs::read_to_string(instance.lock_path()).expect("lock file readable after drop");
    assert_eq!(pid_text.trim(), std::process::id().to_string());

    let mut second = instance
        .acquire()
        .expect("re-acquire after Drop must succeed immediately");
    second.release();

    let third = instance
        .acquire()
        .expect("re-acquire after explicit release() must succeed immediately");
    drop(third);
}

#[cfg(not(windows))]
#[test]
fn single_instance_fails_closed_on_non_windows_targets() {
    let sandbox = TempDir::new("non-windows");
    let instance = Win32SingleInstance::in_dir(&sandbox.path, "qa-test");
    assert_eq!(instance.acquire().err(), Some(SingleInstanceError::Io));
}

#[test]
fn invalid_shortcuts_fail_in_parser_before_any_win32_register_hotkey_call() {
    let hotkey = Win32GlobalHotkey::new();
    let noop: HotkeyCallback = Arc::new(|| {});

    let empty = hotkey
        .register("", Arc::clone(&noop))
        .expect_err("empty shortcut must fail before Win32");
    assert_eq!(
        empty,
        HotkeyError::InvalidShortcut(ShortcutParseError::Empty)
    );
    assert_eq!(empty.to_string(), "Enter a shortcut");

    let unknown = hotkey
        .register("Ctrl+BadKey999", Arc::clone(&noop))
        .expect_err("unknown key must fail before Win32");
    assert_eq!(
        unknown,
        HotkeyError::InvalidShortcut(ShortcutParseError::UnsupportedKey("badkey999".to_owned()))
    );

    let mod_only = hotkey
        .register("Ctrl+Shift", Arc::clone(&noop))
        .expect_err("modifier-only must fail before Win32");
    assert_eq!(
        mod_only,
        HotkeyError::InvalidShortcut(ShortcutParseError::MissingNonModifier)
    );

    let multi = hotkey
        .register("Ctrl+A+B", noop)
        .expect_err("multiple non-modifiers must fail before Win32");
    assert_eq!(
        multi,
        HotkeyError::InvalidShortcut(ShortcutParseError::MultipleNonModifiers)
    );
}

#[test]
fn win32_startup_validates_before_registry_and_redacts_debug_without_touching_hkcu() {
    assert_eq!(
        Win32Startup::new("", &[]).err(),
        Some(StartupError::InvalidCommand(
            StartupFormatError::EmptyExecutable
        ))
    );
    assert_eq!(
        Win32Startup::new("app.exe\n--bad", &[]).err(),
        Some(StartupError::InvalidCommand(
            StartupFormatError::UnsafeCharacters
        ))
    );
    assert_eq!(
        Win32Startup::new("app.exe", &["--ok", "bad\0arg"]).err(),
        Some(StartupError::InvalidCommand(
            StartupFormatError::UnsafeCharacters
        ))
    );

    let startup = Win32Startup::new(r"C:\Program Files\WhisperLive\whisperlive.exe", &["--tray"])
        .expect("valid command constructs Win32Startup purely in memory");
    assert_eq!(
        startup.command_value(),
        r#""C:\Program Files\WhisperLive\whisperlive.exe" "--tray""#
    );
    let dbg = format!("{startup:?}");
    assert!(dbg.contains("Win32Startup"));
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("Program Files"));
    assert!(!dbg.contains("whisperlive.exe"));
}
