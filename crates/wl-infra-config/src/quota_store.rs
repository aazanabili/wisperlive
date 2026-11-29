//! `QuotaStorePort` adapter bound to ONE explicit directory (`quota_state.json`).
//!
//! Shares [`guard_writable_directory`] with `ConfigStore` so writes targeting the
//! production directory fail closed with `ProductionWriteForbidden` before creating
//! any temp file or directory (Phase 25, binding C1).

use std::path::{Path, PathBuf};

use wl_app::{QuotaStorePort, StoreError};

use crate::atomic_file;
use crate::config_store::{guard_writable_directory, read_bytes_at};
use crate::paths::QUOTA_FILE;

pub struct QuotaStore {
    directory: PathBuf,
}

impl QuotaStore {
    /// Explicit-directory constructor (never defaults to production).
    pub fn for_directory(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn target(&self) -> PathBuf {
        self.directory.join(QUOTA_FILE)
    }
}

impl QuotaStorePort for QuotaStore {
    fn read_bytes(&self) -> Result<Option<Vec<u8>>, StoreError> {
        read_bytes_at(&self.target())
    }

    fn write_atomic(&self, bytes: &[u8]) -> Result<(), StoreError> {
        guard_writable_directory(&self.directory)?;
        atomic_file::write_atomic(&self.target(), bytes)
    }
}
