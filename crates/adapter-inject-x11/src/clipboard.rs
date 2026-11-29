//! pyperclip-parity clipboard (a5 §6.2): `xclip` / `xsel` SUBPROCESSES —
//! exactly what pyperclip shells out to, achieved with `std::process::Command`
//! and NO new crate.
//!
//! Security posture (a5 §6.2 / security policy §A): the phrase travels ONLY
//! through a PIPED STDIN — never argv (no process-list leak), never a shell
//! string (no injection surface); argv carries fixed literals only. Missing
//! binary / non-zero exit degrades: read → `None` (unreadable ⇒ no restore),
//! write → [`CopyError::Unavailable`] (policy's single busy surface). No
//! Wayland `wl-copy` (ADR 0001 §6 keeps Wayland out) — degrade honestly.
//! Nothing here runs during `cargo test` / `cargo clippy` (no tests in this
//! crate; compilation spawns nothing).

use wl_app::ports::clipboard::{ClipboardPort, CopyError};

#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

/// The classic one-shot clipboard (stateless — every call is one subprocess,
/// mirroring pyperclip's per-call model).
#[derive(Debug, Default, Clone, Copy)]
pub struct X11Clipboard;

impl ClipboardPort for X11Clipboard {
    fn read_safe(&self) -> Option<String> {
        read_impl()
    }

    fn copy(&self, text: &str) -> Result<(), CopyError> {
        copy_impl(text)
    }
}

/// `_read_clipboard_safe` parity through pyperclip's own mechanism: try
/// `xclip`, fall back to `xsel` (a5 §6.2), `None` on ANY failure — missing
/// binary, non-zero exit (no display / no selection), or non-UTF-8 bytes
/// (pyperclip's decode raising ⇒ unreadable).
#[cfg(target_os = "linux")]
fn read_impl() -> Option<String> {
    run_read("xclip", &["-selection", "clipboard", "-out"])
        .or_else(|| run_read("xsel", &["--clipboard", "--output"]))
}

#[cfg(not(target_os = "linux"))]
fn read_impl() -> Option<String> {
    None
}

/// ONE `xclip`/`xsel` write attempt (retry is POLICY — auto_typer
/// `_copy_with_retry`). Every failure class collapses to
/// [`CopyError::Unavailable`] (a5 §6.2): policy maps it to the one
/// user-safe busy surface, so the user never reads an `xclip` lecture.
#[cfg(target_os = "linux")]
fn copy_impl(text: &str) -> Result<(), CopyError> {
    run_write("xclip", &["-selection", "clipboard", "-in"], text)
        .or_else(|_| run_write("xsel", &["--clipboard", "--input"], text))
}

#[cfg(not(target_os = "linux"))]
fn copy_impl(_text: &str) -> Result<(), CopyError> {
    Err(CopyError::Unavailable)
}

/// One read subprocess: `output()` captures stdout+stderr (bounded by the
/// pipe, closed when the child exits — xclip/xsel do not stream), and a
/// non-success exit degrades to `None`.
#[cfg(target_os = "linux")]
fn run_read(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// One write subprocess with PIPED stdin: spawn failure (binary absent) and
/// EOF/completion failures are all [`CopyError::Unavailable`]. Dropping the
/// stdin handle closes the pipe — that EOF is what lets xclip/xsel commit
/// the selection before we wait for the exit status.
#[cfg(target_os = "linux")]
fn run_write(program: &str, args: &[&str], text: &str) -> Result<(), CopyError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| CopyError::Unavailable)?;
    let mut stdin = child.stdin.take().ok_or(CopyError::Unavailable)?;
    stdin
        .write_all(text.as_bytes())
        .map_err(|_| CopyError::Unavailable)?;
    drop(stdin); // EOF — the child now owns the bytes and releases its hold
    let status = child.wait().map_err(|_| CopyError::Unavailable)?;
    if status.success() {
        Ok(())
    } else {
        Err(CopyError::Unavailable)
    }
}
