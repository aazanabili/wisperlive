//! Atomic write with Python `_atomic_write` parity (A6 §7 A1–A6):
//!
//! * A1 `mkdir -p` the parent;
//! * A2 optional `O_CREAT|O_EXCL` reservation (`no_overwrite` mode);
//! * A3 temp file in the SAME directory (`.config.json.` prefix, `create_new`
//!   retry loop — mkstemp semantics, hand-rolled: no extra crates allowed);
//! * A4 write → flush → fsync(file), THEN A5 atomic `fs::rename` (Windows:
//!   `MoveFileEx MOVEFILE_REPLACE_EXISTING` = Python `os.replace`);
//! * A6 any failure before replace unlinks the temp — the target is never
//!   partially visible;
//! * D-2 (A3 divergence register): on POSIX the parent directory is fsynced
//!   after replace — strictly stronger than Python, never weaker.
//!
//! `content` is LOGICAL (LF) bytes: line endings are translated to the
//! platform convention here, exactly like Python's text-mode temp file
//! (`newline=None` → `os.linesep`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::StoreError;

use crate::paths::CONFIG_FILE;

const TEMP_ATTEMPTS: u32 = 100;

fn io_error(error: io::Error) -> StoreError {
    StoreError::Io(error.to_string())
}

/// A3/A6 A1–A6: replace `path` atomically with `content`.
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<(), StoreError> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory).map_err(io_error)?;
    let bytes = platform_bytes(content);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(CONFIG_FILE);

    let (mut file, temporary) = create_temp_file(directory, file_name)?;
    let staged = stage(&mut file, &bytes);
    // Close before rename/cleanup: Windows cannot unlink an open file.
    drop(file);
    let mut result = match staged {
        Ok(()) => fs::rename(&temporary, path).map_err(io_error),
        Err(error) => Err(error),
    };
    if result.is_ok() {
        // D-2 strengthening: fsync the directory entry after replace.
        // Intentionally unconditional: off Unix this is a no-op (Windows
        // gets durable replacement semantics from `MoveFileEx`, and Python
        // does no directory fsync there either).
        result = sync_parent_directory(directory);
    }
    if result.is_err() {
        // A6: unlink temp; the target was never touched (or, post-rename on
        // a dir-fsync failure, holds complete content the next run re-reads).
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// A2/A7: `O_EXCL` reservation semantics for legacy migration. `Ok(false)` =
/// target already exists (another writer won; caller prefers the canonical
/// file). An untouched 0-byte reservation is unlinked if the replace fails.
pub fn write_atomic_no_overwrite(path: &Path, content: &[u8]) -> Result<bool, StoreError> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(directory).map_err(io_error)?;
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => drop(file),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(io_error(error)),
    }
    match write_atomic(path, content) {
        Ok(()) => Ok(true),
        Err(error) => {
            // Only remove the reservation itself (still 0 bytes); a completed
            // replace is left in place and reported as the original error.
            let untouched = fs::metadata(path)
                .map(|meta| meta.len() == 0)
                .unwrap_or(false);
            if untouched {
                let _ = fs::remove_file(path);
            }
            Err(error)
        }
    }
}

fn stage(file: &mut File, bytes: &[u8]) -> Result<(), StoreError> {
    file.write_all(bytes).map_err(io_error)?;
    file.flush().map_err(io_error)?;
    file.sync_all().map_err(io_error)
}

fn create_temp_file(directory: &Path, file_name: &str) -> Result<(File, PathBuf), StoreError> {
    for attempt in 0..TEMP_ATTEMPTS {
        let path = directory.join(temp_name(file_name, attempt));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error(error)),
        }
    }
    Err(StoreError::Io(
        "temporary file name space exhausted".to_owned(),
    ))
}

/// mkstemp-equivalent uniqueness without extra crates: pid + wall-clock
/// nanos + an in-process counter, with `create_new` enforcing exclusivity.
fn temp_name(file_name: &str, attempt: u32) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!(".{file_name}.{pid:x}{nonce:x}{counter:x}{attempt:x}")
}

/// Python text-mode translation: `\n` → `\r\n` on Windows, identity on POSIX.
/// Callers must pass LOGICAL LF content (the serialization profile
/// guarantees it; JSON escapes any newline inside string values).
fn platform_bytes(content: &[u8]) -> Vec<u8> {
    if !cfg!(windows) {
        return content.to_vec();
    }
    let mut translated = Vec::with_capacity(content.len() + 16);
    for byte in content {
        if *byte == b'\n' {
            translated.push(b'\r');
        }
        translated.push(*byte);
    }
    translated
}

/// D-2 strengthening (POSIX): fsync the directory entry after a successful
/// replace — strictly stronger than Python, never weaker (A6 §7).
#[cfg(unix)]
fn sync_parent_directory(directory: &Path) -> Result<(), StoreError> {
    let handle = File::open(directory).map_err(io_error)?;
    handle.sync_all().map_err(io_error)
}

/// Windows: no directory fsync (Python parity — text-mode `os.replace` has
/// no dir-fsync either); `MoveFileEx` provides the replacement guarantee.
#[cfg(not(unix))]
fn sync_parent_directory(_directory: &Path) -> Result<(), StoreError> {
    Ok(())
}
