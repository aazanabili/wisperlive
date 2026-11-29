//! Rotating file logger (`app_logging.py` parity, D11-redacted).
//!
//! Refuses any write to `production_config_directory()` or its descendants
//! (e.g. `%LOCALAPPDATA%\WhisperLive\logs`) while `WRITE-PATH-ON-PROD` stays OFF.
//! Sanitizes CR/LF/NUL log lines, keeps basenames only via `sanitize_basename`,
//! and never prints paths in `Debug`.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use wl_app::StoreError;

use crate::config_store::guard_writable_tree;

pub const LOG_FILE_NAME: &str = "whisperlive.log";
pub const MAX_LOG_BYTES: u64 = 1_048_576;
pub const LOG_BACKUP_COUNT: usize = 3;

const MAX_LOG_LINE_LEN: usize = 2048;

/// Extract only the filename component, never exposing parent directories (`D11`).
pub fn sanitize_basename(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    let base = trimmed
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("");
    if base.is_empty() || base == "." || base == ".." {
        return "<file>".to_owned();
    }
    sanitize_log_line(base)
}

/// Strip control characters (`\r`, `\n`, `\0`) to block log injection (CWE-117).
pub fn sanitize_log_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_LOG_LINE_LEN));
    for ch in raw.chars() {
        if out.len() >= MAX_LOG_LINE_LEN {
            break;
        }
        match ch {
            '\r' | '\n' | '\0' => out.push(' '),
            c if c.is_control() && c != '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

pub struct RotatingFileLogger {
    directory: PathBuf,
    max_bytes: u64,
    backup_count: usize,
    lock: Mutex<()>,
}

impl RotatingFileLogger {
    pub fn new(directory: impl Into<PathBuf>, max_bytes: u64, backup_count: usize) -> Self {
        Self {
            directory: directory.into(),
            max_bytes: max_bytes.max(64),
            backup_count,
            lock: Mutex::new(()),
        }
    }

    pub fn with_defaults(directory: impl Into<PathBuf>) -> Self {
        Self::new(directory, MAX_LOG_BYTES, LOG_BACKUP_COUNT)
    }

    pub fn log_path(&self) -> PathBuf {
        self.directory.join(LOG_FILE_NAME)
    }

    pub fn log(&self, level: &str, message: &str) -> Result<(), StoreError> {
        guard_writable_tree(&self.directory)?;
        let _guard = match self.lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        fs::create_dir_all(&self.directory).map_err(|_| StoreError::Io("log dir error".into()))?;
        let level_clean = sanitize_log_line(level);
        let msg_clean = sanitize_log_line(message);
        let entry = format!("[{level_clean}] {msg_clean}\n");
        let path = self.log_path();
        self.rotate_if_needed(&path, entry.len() as u64)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|_| StoreError::Io("log open failed".into()))?;
        file.write_all(entry.as_bytes())
            .map_err(|_| StoreError::Io("log write failed".into()))
    }

    fn rotate_if_needed(&self, active: &Path, incoming_len: u64) -> Result<(), StoreError> {
        let current_len = match fs::metadata(active) {
            Ok(meta) => meta.len(),
            Err(_) => return Ok(()),
        };
        if current_len.saturating_add(incoming_len) <= self.max_bytes {
            return Ok(());
        }
        if self.backup_count == 0 {
            let _ = fs::remove_file(active);
            return Ok(());
        }
        let oldest = self.backup_path(self.backup_count);
        let _ = fs::remove_file(oldest);
        for index in (1..self.backup_count).rev() {
            let src = self.backup_path(index);
            let dst = self.backup_path(index + 1);
            if src.exists() {
                let _ = fs::rename(src, dst);
            }
        }
        let first_backup = self.backup_path(1);
        fs::rename(active, first_backup).map_err(|_| StoreError::Io("log rotate failed".into()))
    }

    fn backup_path(&self, index: usize) -> PathBuf {
        self.directory.join(format!("{LOG_FILE_NAME}.{index}"))
    }
}

impl fmt::Debug for RotatingFileLogger {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RotatingFileLogger")
            .field("directory", &"<redacted>")
            .field("max_bytes", &self.max_bytes)
            .field("backup_count", &self.backup_count)
            .finish()
    }
}
