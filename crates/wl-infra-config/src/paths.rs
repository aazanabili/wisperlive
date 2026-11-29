//! Config path resolution, evaluated on EVERY call (env may change under
//! tests) — Python `config_manager._config_directory` parity.

use std::path::PathBuf;

pub const CONFIG_FILE: &str = "config.json";
pub const QUOTA_FILE: &str = "quota_state.json";
pub const CONFIG_SUBDIR: &str = "WhisperLive";

/// `Path.home()` parity from the environment. `std::env::home_dir` is
/// deprecated on the pinned 1.81 toolchain, so the platform's home variable
/// is read explicitly (USERPROFILE on Windows, HOME on POSIX).
fn home_directory() -> Option<PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    nonempty_var(variable).map(PathBuf::from)
}

fn nonempty_var(variable: &str) -> Option<String> {
    std::env::var(variable)
        .ok()
        .filter(|value| !value.is_empty())
}

/// The PRODUCTION config directory (`WhisperLive` subdir of the platform
/// config root): `%LOCALAPPDATA%` on Windows, `$XDG_CONFIG_HOME` on POSIX,
/// with the same home fallbacks Python uses. `None` means "cannot resolve"
/// — every write path fails closed in that case.
pub fn production_config_directory() -> Option<PathBuf> {
    if cfg!(windows) {
        nonempty_var("LOCALAPPDATA")
            .map(|base| PathBuf::from(base).join(CONFIG_SUBDIR))
            .or_else(|| {
                home_directory().map(|home| home.join("AppData").join("Local").join(CONFIG_SUBDIR))
            })
    } else {
        nonempty_var("XDG_CONFIG_HOME")
            .map(|base| PathBuf::from(base).join(CONFIG_SUBDIR))
            .or_else(|| home_directory().map(|home| home.join(".config").join(CONFIG_SUBDIR)))
    }
}

pub fn production_config_path() -> Option<PathBuf> {
    production_config_directory().map(|directory| directory.join(CONFIG_FILE))
}

pub fn production_quota_path() -> Option<PathBuf> {
    production_config_directory().map(|directory| directory.join(QUOTA_FILE))
}
