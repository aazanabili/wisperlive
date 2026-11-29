//! Pure autostart entry formatting for Win32 HKCU Run and Linux XDG `.desktop`
//! (`startup.py` parity, injection-safe).

use std::fmt;

pub const STARTUP_APP_NAME: &str = "WhisperLive";
pub const WINDOWS_RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
pub const XDG_DESKTOP_FILENAME: &str = "WhisperLive.desktop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupFormatError {
    EmptyExecutable,
    UnsafeCharacters,
}

impl fmt::Display for StartupFormatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::EmptyExecutable => "autostart executable path cannot be empty",
            Self::UnsafeCharacters => "autostart command contains disallowed control characters",
        })
    }
}

impl std::error::Error for StartupFormatError {}

fn has_control_chars(value: &str) -> bool {
    value
        .bytes()
        .any(|b| b == 0 || b == b'\r' || b == b'\n' || (b < 0x20 && b != b'\t'))
}

fn quote_win32_arg(value: &str) -> String {
    let escaped = value.replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn escape_xdg_exec_arg(value: &str) -> String {
    let needs_quotes = value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '$' | '`' | ';'));
    if !needs_quotes {
        return value.to_owned();
    }
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    format!("\"{escaped}\"")
}

/// Build the Windows `HKCU\...\Run` command value (`startup.py` L16-24).
pub fn format_windows_run_command(
    executable: &str,
    args: &[&str],
) -> Result<String, StartupFormatError> {
    let trimmed = executable.trim();
    if trimmed.is_empty() {
        return Err(StartupFormatError::EmptyExecutable);
    }
    if has_control_chars(trimmed) || args.iter().any(|arg| has_control_chars(arg)) {
        return Err(StartupFormatError::UnsafeCharacters);
    }
    let mut parts = vec![quote_win32_arg(trimmed)];
    for arg in args {
        parts.push(quote_win32_arg(arg));
    }
    Ok(parts.join(" "))
}

/// Build a valid XDG autostart `.desktop` file (`startup.py` L30-39).
pub fn format_xdg_desktop_entry(
    executable: &str,
    args: &[&str],
) -> Result<String, StartupFormatError> {
    let trimmed = executable.trim();
    if trimmed.is_empty() {
        return Err(StartupFormatError::EmptyExecutable);
    }
    if has_control_chars(trimmed) || args.iter().any(|arg| has_control_chars(arg)) {
        return Err(StartupFormatError::UnsafeCharacters);
    }
    let mut exec_parts = vec![escape_xdg_exec_arg(trimmed)];
    for arg in args {
        exec_parts.push(escape_xdg_exec_arg(arg));
    }
    let exec_line = exec_parts.join(" ");
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName={STARTUP_APP_NAME}\nExec={exec_line}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    ))
}
