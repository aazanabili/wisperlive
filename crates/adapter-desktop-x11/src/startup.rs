//! XDG autostart `.desktop` writer/remover (`startup.py` parity).
//!
//! Validates command formatting upfront via `wl_app::format_xdg_desktop_entry`
//! and writes atomically in temp/caller-specified autostart directory.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use wl_app::{
    format_xdg_desktop_entry, StartupError, StartupRegistrationPort, XDG_DESKTOP_FILENAME,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct XdgStartup {
    autostart_dir: PathBuf,
    desktop_entry_content: String,
}

impl XdgStartup {
    pub fn in_dir(
        autostart_dir: impl Into<PathBuf>,
        executable: &str,
        args: &[&str],
    ) -> Result<Self, StartupError> {
        let desktop_entry_content = format_xdg_desktop_entry(executable, args)?;
        Ok(Self {
            autostart_dir: autostart_dir.into(),
            desktop_entry_content,
        })
    }

    pub fn xdg_default(executable: &str, args: &[&str]) -> Result<Self, StartupError> {
        let config_root = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })
            .ok_or(StartupError::Unavailable)?;
        Self::in_dir(config_root.join("autostart"), executable, args)
    }

    pub fn desktop_file_path(&self) -> PathBuf {
        self.autostart_dir.join(XDG_DESKTOP_FILENAME)
    }
}

impl fmt::Debug for XdgStartup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("XdgStartup")
            .field("autostart_dir", &"<redacted>")
            .finish()
    }
}

impl StartupRegistrationPort for XdgStartup {
    fn is_enabled(&self) -> bool {
        self.desktop_file_path().is_file()
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), StartupError> {
        let target = self.desktop_file_path();
        if enabled {
            write_atomic_desktop(&target, self.desktop_entry_content.as_bytes())
        } else {
            match fs::remove_file(&target) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(StartupError::Failed),
            }
        }
    }
}

fn write_atomic_desktop(target: &Path, content: &[u8]) -> Result<(), StartupError> {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).map_err(|_| StartupError::Failed)?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(
        ".{XDG_DESKTOP_FILENAME}.{}.{seq}",
        std::process::id()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(content)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(StartupError::Failed);
    }
    if fs::rename(&temp, target).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(StartupError::Failed);
    }
    Ok(())
}
