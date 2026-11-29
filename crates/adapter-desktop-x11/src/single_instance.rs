//! POSIX `flock` non-blocking single-instance lock (`single_instance.py` parity).

use std::fmt;
#[cfg(unix)]
use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::io::{self, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

use wl_app::{SingleInstanceError, SingleInstanceLockHandle, SingleInstancePort};

#[cfg(unix)]
const LOCK_EX: std::ffi::c_int = 2;
#[cfg(unix)]
const LOCK_NB: std::ffi::c_int = 4;
#[cfg(unix)]
const LOCK_UN: std::ffi::c_int = 8;

pub struct UnixSingleInstance {
    directory: PathBuf,
    lock_filename: String,
}

impl UnixSingleInstance {
    pub fn in_dir(directory: impl Into<PathBuf>, app_slug: &str) -> Self {
        Self {
            directory: directory.into(),
            lock_filename: build_lock_filename(app_slug),
        }
    }

    pub fn xdg_runtime(app_slug: &str) -> Self {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        Self::in_dir(dir, app_slug)
    }

    pub fn lock_path(&self) -> PathBuf {
        self.directory.join(&self.lock_filename)
    }
}

impl fmt::Debug for UnixSingleInstance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UnixSingleInstance")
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
        "whisperlive-unix.lock".to_owned()
    } else {
        format!("whisperlive-{clean}.lock")
    }
}

pub struct UnixLockHandle {
    #[cfg(unix)]
    file: Option<File>,
}

impl fmt::Debug for UnixLockHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("UnixLockHandle").finish()
    }
}

impl SingleInstanceLockHandle for UnixLockHandle {
    fn release(&mut self) {
        release_impl(self);
    }
}

impl Drop for UnixLockHandle {
    fn drop(&mut self) {
        self.release();
    }
}

impl SingleInstancePort for UnixSingleInstance {
    fn acquire(&self) -> Result<Box<dyn SingleInstanceLockHandle>, SingleInstanceError> {
        let handle = acquire_impl(&self.directory, &self.lock_filename)?;
        Ok(Box::new(handle))
    }
}

#[cfg(unix)]
fn acquire_impl(directory: &Path, filename: &str) -> Result<UnixLockHandle, SingleInstanceError> {
    fs::create_dir_all(directory).map_err(|_| SingleInstanceError::Io)?;
    let path = directory.join(filename);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(SingleInstanceError::Io);
        }
    }

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|_| SingleInstanceError::Io)?;

    let meta = file.metadata().map_err(|_| SingleInstanceError::Io)?;
    if meta.uid() != unsafe { getuid() } {
        return Err(SingleInstanceError::Io);
    }
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));

    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if matches!(err.kind(), io::ErrorKind::WouldBlock) {
            return Err(SingleInstanceError::AlreadyRunning);
        }
        return Err(SingleInstanceError::Io);
    }

    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.set_len(0);
    let _ = write!(file, "{}", std::process::id());
    let _ = file.flush();
    Ok(UnixLockHandle { file: Some(file) })
}

#[cfg(not(unix))]
fn acquire_impl(
    _directory: &std::path::Path,
    _filename: &str,
) -> Result<UnixLockHandle, SingleInstanceError> {
    Err(SingleInstanceError::Io)
}

#[cfg(unix)]
fn release_impl(handle: &mut UnixLockHandle) {
    let Some(file) = handle.file.take() else {
        return;
    };
    unsafe {
        let _ = flock(file.as_raw_fd(), LOCK_UN);
    }
    drop(file);
}

#[cfg(not(unix))]
fn release_impl(_handle: &mut UnixLockHandle) {}

#[cfg(unix)]
extern "C" {
    fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
    fn getuid() -> u32;
}
