//! `ConfigStorePort` adapter bound to ONE explicit directory.
//!
//! There is no default directory: callers always pass the directory in
//! (Phase 1 writes only ever reach test/temp dirs — binding C1). Both write
//! entry points run a deny-by-default guard FIRST: if the directory resolves
//! to the production config directory — or the production directory cannot be
//! resolved at all — the call fails with a typed error before any temp file,
//! directory, or reservation is created.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use wl_app::{ConfigStorePort, StoreError};

use crate::atomic_file;
use crate::paths::{production_config_directory, CONFIG_FILE};

pub struct ConfigStore {
    directory: PathBuf,
}

impl ConfigStore {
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
        self.directory.join(CONFIG_FILE)
    }

    /// Evaluated on EVERY write (env may change under tests): refuses the
    /// resolved production directory, and refuses everything when it cannot
    /// be resolved (deny-by-default — Phase 1 has no production write path).
    fn guard_writable(&self) -> Result<(), StoreError> {
        guard_writable_directory(&self.directory)
    }
}

/// Shared deny-by-default production-directory guard used by BOTH `ConfigStore`
/// and `QuotaStore` (binding C1): evaluated per call against live environment.
pub(crate) fn guard_writable_directory(directory: &Path) -> Result<(), StoreError> {
    match production_config_directory() {
        Some(production) if paths_equal(&production, directory) => {
            Err(StoreError::ProductionWriteForbidden)
        }
        Some(_) => Ok(()),
        None => Err(StoreError::DirectoryUnavailable),
    }
}

/// Refuses `production_config_directory()` AND any descendant subdirectory
/// (e.g. `%LOCALAPPDATA%\WhisperLive\logs`) while `WRITE-PATH-ON-PROD` stays OFF.
pub(crate) fn guard_writable_tree(directory: &Path) -> Result<(), StoreError> {
    match production_config_directory() {
        Some(production) if path_inside_or_equal(directory, &production) => {
            Err(StoreError::ProductionWriteForbidden)
        }
        Some(_) => Ok(()),
        None => Err(StoreError::DirectoryUnavailable),
    }
}

fn path_inside_or_equal(candidate: &Path, root: &Path) -> bool {
    let resolved_candidate = resolve_with_existing_ancestor(candidate);
    let resolved_root = resolve_with_existing_ancestor(root);
    lexical_inside_or_equal(&path_key(candidate), &path_key(root))
        || lexical_inside_or_equal(&path_key(&resolved_candidate), &path_key(&resolved_root))
}

fn lexical_inside_or_equal(candidate_key: &str, root_key: &str) -> bool {
    if candidate_key == root_key {
        return true;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let Some(rest) = candidate_key.strip_prefix(root_key) else {
        return false;
    };
    rest.starts_with(sep) || rest.starts_with('/') || rest.starts_with('\\')
}

fn resolve_with_existing_ancestor(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    let mut tail = Vec::new();
    loop {
        if let Ok(canonical) = fs::canonicalize(&current) {
            let mut out = canonical;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = current.file_name().map(|s| s.to_os_string()) else {
            return path.to_path_buf();
        };
        tail.push(name);
        if !current.pop() {
            return path.to_path_buf();
        }
    }
}

pub(crate) fn read_bytes_at(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::Io(error.to_string())),
    }
}

/// Lexical key (unified separators, trimmed trailing separators, case-folded
/// on Windows) with a canonicalized fallback so junctions/symlinks that land
/// on the production directory cannot slip past the guard (SecOps-relevant
/// TOCTOU surface: resolution is redone per call, never cached).
fn path_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        key = key.replace('/', "\\").to_lowercase();
    }
    while key.len() > 1 && (key.ends_with('\\') || key.ends_with('/')) {
        key.pop();
    }
    key
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    if path_key(left) == path_key(right) {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left_canonical), Ok(right_canonical)) => {
            path_key(&left_canonical) == path_key(&right_canonical)
        }
        _ => false,
    }
}

impl ConfigStorePort for ConfigStore {
    fn read_bytes(&self) -> Result<Option<Vec<u8>>, StoreError> {
        read_bytes_at(&self.target())
    }

    fn read_legacy_bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
        read_bytes_at(path)
    }

    fn write_atomic(&self, bytes: &[u8]) -> Result<(), StoreError> {
        self.guard_writable()?;
        atomic_file::write_atomic(&self.target(), bytes)
    }

    fn write_atomic_no_overwrite(&self, bytes: &[u8]) -> Result<bool, StoreError> {
        self.guard_writable()?;
        atomic_file::write_atomic_no_overwrite(&self.target(), bytes)
    }

    fn legacy_candidates(&self) -> Vec<PathBuf> {
        // Discovery order (A6 §7 A7 / D-4): executable directory → cwd.
        // There is no "source dir" in a compiled binary, and nothing under
        // the target directory is searched beyond the executable's own dir.
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(executable) = std::env::current_exe() {
            if let Some(directory) = executable.parent() {
                push_unique(&mut candidates, directory.join(CONFIG_FILE));
            }
        }
        if let Ok(working_directory) = std::env::current_dir() {
            push_unique(&mut candidates, working_directory.join(CONFIG_FILE));
        }
        candidates
    }
}

fn push_unique(candidates: &mut Vec<PathBuf>, candidate: PathBuf) {
    let duplicate = candidates
        .iter()
        .any(|existing| path_key(existing) == path_key(&candidate));
    if !duplicate {
        candidates.push(candidate);
    }
}
