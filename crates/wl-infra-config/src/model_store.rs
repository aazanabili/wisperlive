//! Read-only / verify-only GGML and Silero-VAD store (`Phase 23-Core`, D7).
//!
//! Zero network calls, zero file creation, zero mutation. Verifies exact file
//! byte size + streaming SHA-256 against [`ModelManifest`] in 64 KiB chunks,
//! and rejects CT2 (`faster-whisper` / `model.bin`) artifacts fail-closed.

use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use wl_app::{order_version_dirs, ModelVerifyError, VerifiedModelStorePort};
use wl_domain::{
    find_artifact, is_safe_relative_path, DigestVerifier, ModelArtifact, ModelManifest,
    SILERO_VAD_FILE, SILERO_VAD_ID,
};

const CHUNK_BYTES: usize = 64 * 1024;

fn is_safe_model_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw == raw.trim()
        && !raw.contains(['/', '\\', ':', '\0'])
        && raw != "."
        && raw != ".."
}

fn is_ct2_weights_filename(path: &str) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("model.bin"))
}

pub struct VerifiedModelStore;

impl VerifiedModelStore {
    fn verify_artifact_dir(
        &self,
        directory: &Path,
        artifact: &ModelArtifact,
    ) -> Result<PathBuf, ModelVerifyError> {
        let primary = artifact
            .files
            .first()
            .ok_or(ModelVerifyError::NotInManifest)?;
        for entry in &artifact.files {
            if !is_safe_relative_path(&entry.path) {
                return Err(ModelVerifyError::NotInManifest);
            }
            if is_ct2_weights_filename(&entry.path) {
                return Err(ModelVerifyError::UnsupportedFormat);
            }
            let file_path = directory.join(&entry.path);
            self.verify_file(&file_path, &entry.sha256, entry.size)?;
        }
        Ok(directory.join(&primary.path))
    }

    fn candidate_version_dirs(&self, store_dir: &Path, artifact: &ModelArtifact) -> Vec<PathBuf> {
        let model_root = store_dir.join(&artifact.model_id);
        let mut dirs = Vec::new();
        let pinned_dir = model_root.join(artifact.version.to_string());
        if pinned_dir.is_dir() {
            dirs.push(pinned_dir.clone());
        }
        if let Ok(entries) = fs::read_dir(&model_root) {
            let mut names = Vec::new();
            for entry in entries.flatten() {
                if matches!(entry.file_type(), Ok(kind) if kind.is_dir()) {
                    if let Some(name) = entry.file_name().to_str() {
                        names.push(name.to_owned());
                    }
                }
            }
            for ordered in order_version_dirs(&model_root, names) {
                if ordered != pinned_dir {
                    dirs.push(ordered);
                }
            }
        }
        dirs
    }
}

impl VerifiedModelStorePort for VerifiedModelStore {
    fn verify_file(
        &self,
        path: &Path,
        expected_sha256: &str,
        expected_size: u64,
    ) -> Result<(), ModelVerifyError> {
        if !path.is_file() {
            return Err(ModelVerifyError::NotFound);
        }
        let metadata = fs::metadata(path).map_err(|_| ModelVerifyError::Io)?;
        if metadata.len() != expected_size {
            return Err(ModelVerifyError::SizeMismatch);
        }
        let file = File::open(path).map_err(|_| ModelVerifyError::Io)?;
        let mut reader = BufReader::new(file);
        let mut verifier = DigestVerifier::new(expected_sha256);
        let mut buf = [0u8; CHUNK_BYTES];
        loop {
            let read = reader.read(&mut buf).map_err(|_| ModelVerifyError::Io)?;
            if read == 0 {
                break;
            }
            verifier.update(&buf[..read]);
        }
        if verifier.byte_count() != expected_size {
            return Err(ModelVerifyError::SizeMismatch);
        }
        if !verifier.matches(None) {
            return Err(ModelVerifyError::DigestMismatch);
        }
        Ok(())
    }

    fn locate_verified_ggml(
        &self,
        store_dir: &Path,
        manifest: &ModelManifest,
        model_id: &str,
    ) -> Result<PathBuf, ModelVerifyError> {
        if model_id.starts_with("faster-whisper") {
            return Err(ModelVerifyError::UnsupportedFormat);
        }
        if !is_safe_model_id(model_id) {
            return Err(ModelVerifyError::NotInManifest);
        }
        if store_dir.join(model_id).join("model.bin").is_file() {
            return Err(ModelVerifyError::UnsupportedFormat);
        }
        let artifact = find_artifact(manifest, model_id).ok_or(ModelVerifyError::NotInManifest)?;
        if artifact.kind != "whisper-ggml" {
            return Err(ModelVerifyError::UnsupportedFormat);
        }
        let primary = artifact
            .files
            .first()
            .ok_or(ModelVerifyError::NotInManifest)?;
        if !is_safe_relative_path(&primary.path) {
            return Err(ModelVerifyError::NotInManifest);
        }
        let mut last_err = ModelVerifyError::NotFound;
        let flat_primary = store_dir.join(model_id).join(&primary.path);
        if flat_primary.is_file() {
            match self.verify_artifact_dir(&store_dir.join(model_id), artifact) {
                Ok(path) => return Ok(path),
                Err(err) => last_err = err,
            }
        }
        for version_dir in self.candidate_version_dirs(store_dir, artifact) {
            if version_dir.join("model.bin").is_file() {
                return Err(ModelVerifyError::UnsupportedFormat);
            }
            match self.verify_artifact_dir(&version_dir, artifact) {
                Ok(path) => return Ok(path),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn locate_verified_silero(
        &self,
        store_dir: &Path,
        manifest: &ModelManifest,
    ) -> Result<PathBuf, ModelVerifyError> {
        let artifact =
            find_artifact(manifest, SILERO_VAD_ID).ok_or(ModelVerifyError::NotInManifest)?;
        if artifact.kind != "silero-vad" {
            return Err(ModelVerifyError::UnsupportedFormat);
        }
        let entry = artifact
            .files
            .first()
            .ok_or(ModelVerifyError::NotInManifest)?;
        if !is_safe_relative_path(&entry.path) {
            return Err(ModelVerifyError::NotInManifest);
        }
        let flat = store_dir.join(SILERO_VAD_FILE);
        if flat.is_file() {
            self.verify_file(&flat, &entry.sha256, entry.size)?;
            return Ok(flat);
        }
        for version_dir in self.candidate_version_dirs(store_dir, artifact) {
            let candidate = version_dir.join(&entry.path);
            if candidate.is_file() {
                self.verify_file(&candidate, &entry.sha256, entry.size)?;
                return Ok(candidate);
            }
        }
        Err(ModelVerifyError::NotFound)
    }
}
