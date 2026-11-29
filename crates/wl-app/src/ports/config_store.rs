//! The config store port: every byte of file I/O the application performs
//! flows through this seam (no `std::fs` in the application layer).

use std::path::{Path, PathBuf};

use crate::error::StoreError;

pub trait ConfigStorePort {
    /// Raw bytes of the canonical config file; `None` when it does not exist.
    fn read_bytes(&self) -> Result<Option<Vec<u8>>, StoreError>;

    /// Read one legacy discovery candidate in place. Phase 1 never migrates
    /// legacy files into the canonical path (read-only binding C1), so this
    /// exists purely for the read path (A3 §2/D-4: no source dir).
    fn read_legacy_bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, StoreError>;

    /// Atomic temp+fsync+replace (A6 §7 A1–A6). `bytes` are LOGICAL (LF)
    /// content — the adapter applies the platform line endings, exactly as
    /// Python's text-mode temp file did. Refuses the production config
    /// directory BEFORE creating any temp file or directory (binding C1).
    fn write_atomic(&self, bytes: &[u8]) -> Result<(), StoreError>;

    /// `O_EXCL` reservation semantics for legacy migration (A2). `Ok(false)`
    /// means the target already existed — the caller prefers the canonical
    /// file (Python `migrated == False` branch). Never used against the
    /// production path in Phase 1.
    fn write_atomic_no_overwrite(&self, bytes: &[u8]) -> Result<bool, StoreError>;

    /// Legacy discovery order: executable directory → cwd, de-duplicated.
    fn legacy_candidates(&self) -> Vec<PathBuf>;
}
