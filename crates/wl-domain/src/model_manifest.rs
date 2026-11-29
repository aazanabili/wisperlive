//! GGML & Silero-VAD manifest schema + streaming SHA-256 verification
//! (`model_manifest.py` parity with fail-closed CT2 rejection, D7 supply chain).
//!
//! Pure domain parser/verifier: zero filesystem or network I/O. Copies Silero's
//! commit-pinned digest verbatim from `assets/models_manifest.json` and rejects
//! CT2/`faster-whisper` or unpinned all-zero placeholder manifests fail-closed.

use std::collections::BTreeSet;
use std::fmt;

use serde_json::Value;

use crate::sha256::{ct_eq_bytes, Sha256};

/// Silero-VAD artifact identifier & filename (`assets/models_manifest.json`).
pub const SILERO_VAD_ID: &str = "silero-vad";
pub const SILERO_VAD_FILE: &str = "silero_vad.onnx";
/// Commit-pinned SHA-256 copied verbatim from `assets/models_manifest.json:164`.
pub const SILERO_VAD_SHA256: &str =
    "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3";
/// Exact byte size copied verbatim from `assets/models_manifest.json:165`.
pub const SILERO_VAD_SIZE: u64 = 2_327_524;

/// Kinds permitted in Rust local store (`faster-whisper` CT2 fails closed).
pub const RUST_KNOWN_KINDS: [&str; 2] = ["whisper-ggml", "silero-vad"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestError {
    InvalidFormat,
    InvalidVersion,
    MissingModels,
    InvalidModelId,
    DuplicateModelId,
    EmptyFiles,
    InvalidPath,
    InvalidUrl,
    InvalidDigest,
    InvalidSize,
    InvalidRepoSha,
    InvalidLicense,
    UnsupportedKind,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidFormat => "manifest must be a JSON object or entry array",
            Self::InvalidVersion => "manifest version must be a positive integer",
            Self::MissingModels => "manifest 'models' must be a list",
            Self::InvalidModelId => "model entry is missing a non-empty model_id",
            Self::DuplicateModelId => "manifest contains a duplicate model_id",
            Self::EmptyFiles => "model entry 'files' must be a non-empty list",
            Self::InvalidPath => "manifest file path must be safe and relative",
            Self::InvalidUrl => "manifest URL must be HTTPS with a host and no credentials/query/fragment",
            Self::InvalidDigest => "manifest sha256 must be 64 non-placeholder lowercase hex chars",
            Self::InvalidSize => "manifest size must be a positive integer",
            Self::InvalidRepoSha => "manifest hf_repo_sha must be 40 lowercase hex chars",
            Self::InvalidLicense => "manifest license must be a string",
            Self::UnsupportedKind => "model kind is unsupported by this Rust GGML/Silero build (faster-whisper fails closed)",
        })
    }
}

impl std::error::Error for ManifestError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFile {
    pub path: String,
    pub urls: Vec<String>,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelArtifact {
    pub model_id: String,
    pub version: u64,
    pub files: Vec<ModelFile>,
    pub hf_repo_sha: String,
    pub license: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelManifest {
    pub version: u64,
    pub artifacts: Vec<ModelArtifact>,
}

/// True iff `value` is 64 lowercase hex characters and NOT an all-zero placeholder.
pub fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && !value.bytes().all(|b| b == b'0')
}

/// True iff `raw` is a clean relative path without drive letters, roots, NUL, or `.` / `..` segments.
pub fn is_safe_relative_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') || raw.starts_with('/') || raw.starts_with('\\') {
        return false;
    }
    if raw.contains(':') {
        return false;
    }
    !raw.replace('\\', "/")
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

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

fn is_lower_hex_40(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn require_https_url(value: &Value) -> Result<String, ManifestError> {
    let raw = value.as_str().ok_or(ManifestError::InvalidUrl)?;
    if raw.is_empty() {
        return Err(ManifestError::InvalidUrl);
    }
    let parsed = url::Url::parse(raw).map_err(|_| ManifestError::InvalidUrl)?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err(ManifestError::InvalidUrl);
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ManifestError::InvalidUrl);
    }
    Ok(raw.to_owned())
}

fn require_relative_path(value: Option<&Value>) -> Result<String, ManifestError> {
    let raw = value
        .and_then(Value::as_str)
        .ok_or(ManifestError::InvalidPath)?;
    if !is_safe_relative_path(raw) {
        return Err(ManifestError::InvalidPath);
    }
    Ok(raw.to_owned())
}

fn parse_pos_u64(value: Option<&Value>) -> Option<u64> {
    let num = match value? {
        Value::Number(n) if n.is_u64() => n.as_u64()?,
        _ => return None,
    };
    (num >= 1).then_some(num)
}

fn parse_file(raw: &Value, kind: &str) -> Result<ModelFile, ManifestError> {
    let obj = raw.as_object().ok_or(ManifestError::InvalidFormat)?;
    let path = require_relative_path(obj.get("path"))?;
    if kind == "whisper-ggml" && is_ct2_weights_filename(&path) {
        return Err(ManifestError::UnsupportedKind);
    }
    let url_list = obj
        .get("url")
        .or_else(|| obj.get("urls"))
        .and_then(Value::as_array)
        .ok_or(ManifestError::InvalidUrl)?;
    if url_list.is_empty() {
        return Err(ManifestError::InvalidUrl);
    }
    let mut urls = Vec::with_capacity(url_list.len());
    for u in url_list {
        urls.push(require_https_url(u)?);
    }
    let digest = obj
        .get("sha256")
        .and_then(Value::as_str)
        .ok_or(ManifestError::InvalidDigest)?;
    if !is_valid_sha256_hex(digest) {
        return Err(ManifestError::InvalidDigest);
    }
    let size = parse_pos_u64(obj.get("size")).ok_or(ManifestError::InvalidSize)?;
    Ok(ModelFile {
        path,
        urls,
        sha256: digest.to_owned(),
        size,
    })
}

fn parse_entry(raw: &Value, seen: &mut BTreeSet<String>) -> Result<ModelArtifact, ManifestError> {
    let obj = raw.as_object().ok_or(ManifestError::InvalidFormat)?;
    let model_id = obj
        .get("model_id")
        .and_then(Value::as_str)
        .ok_or(ManifestError::InvalidModelId)?;
    if !is_safe_model_id(model_id) {
        return Err(ManifestError::InvalidModelId);
    }
    if !seen.insert(model_id.to_owned()) {
        return Err(ManifestError::DuplicateModelId);
    }
    let kind = match obj.get("kind") {
        None => return Err(ManifestError::UnsupportedKind),
        Some(Value::String(k)) if RUST_KNOWN_KINDS.contains(&k.as_str()) => k.clone(),
        _ => return Err(ManifestError::UnsupportedKind),
    };
    let version = match obj.get("version") {
        None => 1,
        Some(v) => parse_pos_u64(Some(v)).ok_or(ManifestError::InvalidVersion)?,
    };
    let raw_files = obj
        .get("files")
        .and_then(Value::as_array)
        .ok_or(ManifestError::EmptyFiles)?;
    if raw_files.is_empty() {
        return Err(ManifestError::EmptyFiles);
    }
    let mut files = Vec::with_capacity(raw_files.len());
    for entry in raw_files {
        files.push(parse_file(entry, &kind)?);
    }
    let hf_repo_sha = match obj.get("hf_repo_sha") {
        None => String::new(),
        Some(Value::String(s)) if s.is_empty() || is_lower_hex_40(s) => s.clone(),
        _ => return Err(ManifestError::InvalidRepoSha),
    };
    let license = match obj.get("license") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        _ => return Err(ManifestError::InvalidLicense),
    };
    Ok(ModelArtifact {
        model_id: model_id.to_owned(),
        version,
        files,
        hf_repo_sha,
        license,
        kind,
    })
}

/// Parse manifest JSON (`{"version"?: u64, "models": [...]}` or `[...]`).
/// Fails closed on CT2/`faster-whisper` entries or all-zero placeholder hashes.
pub fn parse_manifest(value: &Value) -> Result<ModelManifest, ManifestError> {
    let (raw_entries, version) = match value {
        Value::Array(items) => (items, 1),
        Value::Object(map) => {
            let ver = match map.get("version") {
                None => 1,
                Some(v) => parse_pos_u64(Some(v)).ok_or(ManifestError::InvalidVersion)?,
            };
            let list = map
                .get("models")
                .and_then(Value::as_array)
                .ok_or(ManifestError::MissingModels)?;
            (list, ver)
        }
        _ => return Err(ManifestError::InvalidFormat),
    };
    let mut seen = BTreeSet::new();
    let mut artifacts = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        artifacts.push(parse_entry(raw, &mut seen)?);
    }
    Ok(ModelManifest { version, artifacts })
}

pub fn find_artifact<'a>(manifest: &'a ModelManifest, model_id: &str) -> Option<&'a ModelArtifact> {
    manifest
        .artifacts
        .iter()
        .find(|artifact| artifact.model_id == model_id)
}

/// Incremental SHA-256 verifier with constant-time comparison (D7/A9).
#[derive(Clone)]
pub struct DigestVerifier {
    hasher: Sha256,
    expected: String,
    byte_count: u64,
}

impl DigestVerifier {
    pub fn new(expected_sha256: impl Into<String>) -> Self {
        Self {
            hasher: Sha256::new(),
            expected: expected_sha256.into(),
            byte_count: 0,
        }
    }

    pub fn update(&mut self, chunk: &[u8]) {
        self.hasher.update(chunk);
        self.byte_count = self.byte_count.saturating_add(chunk.len() as u64);
    }

    pub fn byte_count(&self) -> u64 {
        self.byte_count
    }

    pub fn matches(&self, override_expected: Option<&str>) -> bool {
        let expected = override_expected.unwrap_or(&self.expected);
        if !is_valid_sha256_hex(expected) {
            return false;
        }
        let actual = self.hasher.clone().finalize_hex();
        ct_eq_bytes(actual.as_bytes(), expected.as_bytes())
    }
}
