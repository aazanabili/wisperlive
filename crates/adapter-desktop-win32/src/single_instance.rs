//! Win32 non-blocking exclusive file lock for single-instance enforcement
//! (`single_instance.py` parity via `LockFileEx`).

#[cfg(windows)]
use std::ffi::c_void;
use std::fmt;
#[cfg(windows)]
use std::fs::{self, File, OpenOptions};
#[cfg(windows)]
use std::io::{Seek, SeekFrom, Write};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(windows)]
use std::ptr;

use wl_app::{SingleInstanceError, SingleInstanceLockHandle, SingleInstancePort};

#[cfg(windows)]
const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
#[cfg(windows)]
const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
#[cfg(windows)]
const FILE_SHARE_ALL: u32 = 0x0000_0007;
#[cfg(windows)]
const ERROR_LOCK_VIOLATION: u32 = 33;
#[cfg(windows)]
const ERROR_SHARING_VIOLATION: u32 = 32;

pub struct Win32SingleInstance {
    directory: PathBuf,
    lock_filename: String,
}

impl Win32SingleInstance {
    pub fn in_dir(directory: impl Into<PathBuf>, app_slug: &str) -> Self {
        Self {
            directory: directory.into(),
            lock_filename: build_lock_filename(app_slug),
        }
    }

    pub fn system_temp(app_slug: &str) -> Self {
        Self::in_dir(std::env::temp_dir(), app_slug)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.directory.join(&self.lock_filename)
    }
}

impl fmt::Debug for Win32SingleInstance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Win32SingleInstance")
            .field("directory", &"<redacted>")
            .finish()
    }
}

fn build_lock_filename(app_slug: &str) -> String {
    let clean: String = app_slug
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(40)
        .collect();
    if clean.is_empty() {
        "whisperlive-win32.lock".to_owned()
    } else {
        format!("whisperlive-{clean}.lock")
    }
}

pub struct Win32LockHandle {
    #[cfg(windows)]
    file: Option<File>,
}

impl fmt::Debug for Win32LockHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Win32LockHandle").finish()
    }
}

impl SingleInstanceLockHandle for Win32LockHandle {
    fn release(&mut self) {
        release_impl(self);
    }
}

impl Drop for Win32LockHandle {
    fn drop(&mut self) {
        self.release();
    }
}

impl SingleInstancePort for Win32SingleInstance {
    fn acquire(&self) -> Result<Box<dyn SingleInstanceLockHandle>, SingleInstanceError> {
        let handle = acquire_impl(&self.directory, &self.lock_filename)?;
        Ok(Box::new(handle))
    }
}

#[cfg(windows)]
fn acquire_impl(directory: &Path, filename: &str) -> Result<Win32LockHandle, SingleInstanceError> {
    fs::create_dir_all(directory).map_err(|_| SingleInstanceError::Io)?;
    let path = directory.join(filename);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_ALL)
        .open(&path)
        .map_err(|_| SingleInstanceError::Io)?;

    let raw_handle = file.as_raw_handle();
    let mut overlapped = Overlapped::zeroed();
    // SAFETY: `raw_handle` is a live file handle and `overlapped` is initialized
    // local storage valid for the synchronous `LockFileEx` call.
    let locked = unsafe {
        LockFileEx(
            raw_handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if locked == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_LOCK_VIOLATION || code == ERROR_SHARING_VIOLATION {
            return Err(SingleInstanceError::AlreadyRunning);
        }
        return Err(SingleInstanceError::Io);
    }

    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.set_len(0);
    let _ = write!(file, "{}", std::process::id());
    let _ = file.flush();

    Ok(Win32LockHandle { file: Some(file) })
}

#[cfg(not(windows))]
fn acquire_impl(
    _directory: &std::path::Path,
    _filename: &str,
) -> Result<Win32LockHandle, SingleInstanceError> {
    Err(SingleInstanceError::Io)
}

#[cfg(windows)]
fn release_impl(handle: &mut Win32LockHandle) {
    let Some(file) = handle.file.take() else {
        return;
    };
    let raw = file.as_raw_handle();
    let mut overlapped = Overlapped::zeroed();
    // SAFETY: unlocks the 1-byte range locked in `acquire_impl` before closing `File`.
    unsafe {
        let _ = UnlockFileEx(raw, 0, 1, 0, &mut overlapped);
    }
    drop(file);
}

#[cfg(not(windows))]
fn release_impl(_handle: &mut Win32LockHandle) {}

#[cfg(windows)]
#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: *mut c_void,
}

#[cfg(windows)]
impl Overlapped {
    fn zeroed() -> Self {
        Self {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: ptr::null_mut(),
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn LockFileEx(
        h_file: *mut c_void,
        dw_flags: u32,
        dw_reserved: u32,
        n_number_of_bytes_to_lock_low: u32,
        n_number_of_bytes_to_lock_high: u32,
        lp_overlapped: *mut Overlapped,
    ) -> i32;
    fn UnlockFileEx(
        h_file: *mut c_void,
        dw_reserved: u32,
        n_number_of_bytes_to_unlock_low: u32,
        n_number_of_bytes_to_unlock_high: u32,
        lp_overlapped: *mut Overlapped,
    ) -> i32;
    fn GetLastError() -> u32;
}
