//! Phase 22 — Linux/X11 & XDG desktop adapter temp-dir and pre-dlopen tests
//! (`adapter-desktop-x11`, QA-owned).
//!
//! Safety invariants:
//! - Isolated temp subdirectory ONLY (never writes to `$XDG_CONFIG_HOME`,
//!   `$HOME/.config`, or `$XDG_RUNTIME_DIR`).
//! - ZERO valid X11 `XGrabKey` grabs on Linux hosts.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use adapter_desktop_x11::{UnixSingleInstance, X11GlobalHotkey, X11Tray, XdgStartup};
use wl_app::{
    GlobalHotkeyPort, HotkeyCallback, HotkeyError, ShortcutParseError, StartupError,
    StartupFormatError, StartupRegistrationPort, TrayError, TrayPort, XDG_DESKTOP_FILENAME,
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
            "wl-qa-x11-desktop-{}-{label}-{nanos:x}-{counter:x}",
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
fn xdg_startup_toggles_desktop_entry_atomically_and_is_idempotent() {
    let sandbox = TempDir::new("xdg-startup");
    let autostart_dir = sandbox.path.join("autostart");
    let startup = XdgStartup::in_dir(&autostart_dir, "/usr/bin/whisper live", &["--tray"])
        .expect("valid XDG command constructs");

    assert_eq!(
        startup.desktop_file_path(),
        autostart_dir.join(XDG_DESKTOP_FILENAME)
    );
    assert!(!startup.is_enabled(), "must start disabled");

    startup.set_enabled(true).expect("enable writes .desktop");
    assert!(startup.is_enabled());

    let entries: Vec<String> = fs::read_dir(&autostart_dir)
        .expect("autostart dir readable")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        vec![XDG_DESKTOP_FILENAME.to_owned()],
        "atomic write must leave zero temporary files behind"
    );

    let written = fs::read_to_string(startup.desktop_file_path()).expect("desktop file readable");
    assert_eq!(
        written,
        "[Desktop Entry]\nType=Application\nName=WhisperLive\nExec=\"/usr/bin/whisper live\" --tray\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    );

    startup
        .set_enabled(false)
        .expect("disable removes desktop file");
    assert!(!startup.is_enabled());
    assert!(!startup.desktop_file_path().exists());

    // Idempotent disable when already absent.
    startup
        .set_enabled(false)
        .expect("second disable stays idempotent");
    assert!(!startup.is_enabled());
}

#[test]
fn xdg_startup_rejects_empty_and_control_characters_before_disk_io() {
    let sandbox = TempDir::new("xdg-reject");
    let uncreated = sandbox.path.join("never-created-autostart");

    assert_eq!(
        XdgStartup::in_dir(&uncreated, "", &[]).err(),
        Some(StartupError::InvalidCommand(
            StartupFormatError::EmptyExecutable
        ))
    );
    assert_eq!(
        XdgStartup::in_dir(&uncreated, "/usr/bin/app\n--bad", &[]).err(),
        Some(StartupError::InvalidCommand(
            StartupFormatError::UnsafeCharacters
        ))
    );
    assert_eq!(
        XdgStartup::in_dir(&uncreated, "/usr/bin/app", &["arg\0"]).err(),
        Some(StartupError::InvalidCommand(
            StartupFormatError::UnsafeCharacters
        ))
    );
    assert!(
        !uncreated.exists(),
        "invalid XDG startup commands must fail before touching disk"
    );
}

#[test]
fn x11_hotkey_validates_before_dlopen_and_x11_tray_returns_unavailable() {
    let hotkey = X11GlobalHotkey::new();
    let noop: HotkeyCallback = Arc::new(|| {});

    let invalid = hotkey
        .register("Ctrl+Alt+BadKey999", Arc::clone(&noop))
        .expect_err("invalid shortcut must fail before dlopen");
    assert_eq!(
        invalid,
        HotkeyError::InvalidShortcut(ShortcutParseError::UnsupportedKey("badkey999".to_owned()))
    );
    assert_eq!(invalid.to_string(), "Unsupported shortcut key: badkey999");

    #[cfg(not(target_os = "linux"))]
    {
        let unavailable = hotkey
            .register("Ctrl+Alt+Space", noop)
            .expect_err("non-Linux host must return Unavailable");
        assert_eq!(unavailable, HotkeyError::Unavailable);
    }

    let tray = X11Tray;
    assert_eq!(
        tray.start(&[], Arc::new(|_| {})),
        Err(TrayError::Unavailable)
    );
    tray.stop();
}

#[test]
fn xdg_startup_and_unix_single_instance_redact_debug_paths() {
    let sandbox = TempDir::new("debug-redaction");

    let xdg = XdgStartup::in_dir(
        sandbox.path.join("secret-xdg-dir"),
        "/usr/bin/whisperlive",
        &[],
    )
    .expect("valid startup");
    let xdg_dbg = format!("{xdg:?}");
    assert!(xdg_dbg.contains("XdgStartup"));
    assert!(xdg_dbg.contains("<redacted>"));
    assert!(!xdg_dbg.contains("secret-xdg-dir"));
    assert!(!xdg_dbg.contains("wl-qa-x11-desktop"));

    let unix_si = UnixSingleInstance::in_dir(sandbox.path.join("secret-unix-dir"), "qa-test");
    assert!(unix_si.lock_path().ends_with("whisperlive-qa-test.lock"));
    let si_dbg = format!("{unix_si:?}");
    assert!(si_dbg.contains("UnixSingleInstance"));
    assert!(si_dbg.contains("<redacted>"));
    assert!(!si_dbg.contains("secret-unix-dir"));
    assert!(!si_dbg.contains("wl-qa-x11-desktop"));

    assert_eq!(format!("{:?}", X11GlobalHotkey::new()), "X11GlobalHotkey");
}

#[cfg(not(unix))]
#[test]
fn unix_single_instance_fails_closed_on_non_unix_targets() {
    use wl_app::{SingleInstanceError, SingleInstancePort};

    let sandbox = TempDir::new("non-unix");
    let unix_si = UnixSingleInstance::in_dir(&sandbox.path, "qa-test");
    assert_eq!(unix_si.acquire().err(), Some(SingleInstanceError::Io));
}
