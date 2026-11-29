//! Outbound verified-only local model store port (Phase 23-Core, D7).
//!
//! Read & verify ONLY: checks size + streaming SHA-256 against [`ModelManifest`]
//! without ever downloading, creating, or mutating store files, and fails closed
//! on CT2 (`faster-whisper` / `model.bin`) artifacts.

use std::fmt;
use std::path::{Path, PathBuf};

use wl_domain::ModelManifest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelVerifyError {
    NotFound,
    NotInManifest,
    UnsupportedFormat,
    SizeMismatch,
    DigestMismatch,
    Io,
}

impl fmt::Display for ModelVerifyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "verified model file is absent from the store",
            Self::NotInManifest => "model id is not declared in the pinned manifest",
            Self::UnsupportedFormat => {
                "model format is unsupported (faster-whisper/CT2 fails closed)"
            }
            Self::SizeMismatch => "model file byte size does not match pinned manifest",
            Self::DigestMismatch => "model file SHA-256 does not match pinned manifest",
            Self::Io => "i/o failure while reading model store",
        })
    }
}

impl std::error::Error for ModelVerifyError {}

/// Read-only / verify-only GGML & Silero store boundary (`D7`).
pub trait VerifiedModelStorePort: Send + Sync {
    fn verify_file(
        &self,
        path: &Path,
        expected_sha256: &str,
        expected_size: u64,
    ) -> Result<(), ModelVerifyError>;

    fn locate_verified_ggml(
        &self,
        store_dir: &Path,
        manifest: &ModelManifest,
        model_id: &str,
    ) -> Result<PathBuf, ModelVerifyError>;

    fn locate_verified_silero(
        &self,
        store_dir: &Path,
        manifest: &ModelManifest,
    ) -> Result<PathBuf, ModelVerifyError>;
}
