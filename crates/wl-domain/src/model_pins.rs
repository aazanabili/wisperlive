//! Commit-pinned GGML whisper.cpp & Silero-VAD default manifest (`Phase 23`, D7).
//!
//! Pure domain pins: zero filesystem or network calls, zero `unwrap`/`expect`/`panic!`.
//! Every SHA-256 and byte length was verified against upstream LFS / raw-blob hashes
//! on 2026-11-20 (`ggerganov/whisper.cpp` @ `5359861c739e955e79d9a303bcbc70fb988958b1`
//! and `snakers4/silero-vad` @ `bfdc0193023f121ea5b3cc7b176dbed570a68a59`).
//! Contains zero `faster-whisper` / CT2 entries so Rust local stores fail closed.

use crate::model_manifest::{
    ModelArtifact, ModelFile, ModelManifest, SILERO_VAD_FILE, SILERO_VAD_ID, SILERO_VAD_SHA256,
    SILERO_VAD_SIZE,
};

pub const WHISPER_CPP_HF_REPO_SHA: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";
pub const WHISPER_BASE_ID: &str = "whisper-base";
pub const WHISPER_BASE_FILE: &str = "ggml-base.bin";
pub const WHISPER_BASE_SHA256: &str =
    "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe";
pub const WHISPER_BASE_SIZE: u64 = 147_951_465;

pub const WHISPER_SMALL_ID: &str = "whisper-small";
pub const WHISPER_SMALL_FILE: &str = "ggml-small.bin";
pub const WHISPER_SMALL_SHA256: &str =
    "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b";
pub const WHISPER_SMALL_SIZE: u64 = 487_601_967;

pub const SILERO_VAD_HF_REPO_SHA: &str = "bfdc0193023f121ea5b3cc7b176dbed570a68a59";

fn ggml_artifact(model_id: &str, file_name: &str, sha256: &str, size: u64) -> ModelArtifact {
    ModelArtifact {
        model_id: model_id.to_owned(),
        version: 1,
        files: vec![ModelFile {
            path: file_name.to_owned(),
            urls: vec![
                format!(
                    "https://huggingface.co/ggerganov/whisper.cpp/resolve/{WHISPER_CPP_HF_REPO_SHA}/{file_name}"
                ),
                format!(
                    "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/{WHISPER_CPP_HF_REPO_SHA}/{file_name}"
                ),
            ],
            sha256: sha256.to_owned(),
            size,
        }],
        hf_repo_sha: WHISPER_CPP_HF_REPO_SHA.to_owned(),
        license: "MIT".to_owned(),
        kind: "whisper-ggml".to_owned(),
    }
}

/// Built-in commit-pinned GGML + Silero-VAD manifest for Rust verified model stores.
pub fn rust_default_manifest() -> ModelManifest {
    ModelManifest {
        version: 1,
        artifacts: vec![
            ggml_artifact(
                WHISPER_BASE_ID,
                WHISPER_BASE_FILE,
                WHISPER_BASE_SHA256,
                WHISPER_BASE_SIZE,
            ),
            ggml_artifact(
                WHISPER_SMALL_ID,
                WHISPER_SMALL_FILE,
                WHISPER_SMALL_SHA256,
                WHISPER_SMALL_SIZE,
            ),
            ModelArtifact {
                model_id: SILERO_VAD_ID.to_owned(),
                version: 1,
                files: vec![ModelFile {
                    path: SILERO_VAD_FILE.to_owned(),
                    urls: vec![
                        format!(
                            "https://raw.githubusercontent.com/snakers4/silero-vad/{SILERO_VAD_HF_REPO_SHA}/src/silero_vad/data/{SILERO_VAD_FILE}"
                        ),
                        format!(
                            "https://cdn.jsdelivr.net/gh/snakers4/silero-vad@{SILERO_VAD_HF_REPO_SHA}/src/silero_vad/data/{SILERO_VAD_FILE}"
                        ),
                    ],
                    sha256: SILERO_VAD_SHA256.to_owned(),
                    size: SILERO_VAD_SIZE,
                }],
                hf_repo_sha: SILERO_VAD_HF_REPO_SHA.to_owned(),
                license: "MIT".to_owned(),
                kind: "silero-vad".to_owned(),
            },
        ],
    }
}
