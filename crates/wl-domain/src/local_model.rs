//! Local model-tier selection and store-layout math — Python
//! `local_engine.py`'s pure leaves (`MODEL_IDS`/`BASE_MODEL_ID`,
//! `resolve_model_id`, `default_store_dir`, `find_model_dir`'s version
//! ordering) (plan rust-rewrite-phase14-local, step 14.1).
//!
//! WHY here: every rule is a PURE function of its arguments — the environment
//! snapshot arrives as [`StoreDirEnv`] and the platform as [`PlatformKind`],
//! so both branches are testable on any host with NO filesystem and NO
//! environment read. The Phase-1 wl-domain deny list (no `fs`/`env`/`net`/
//! `process`, no `unsafe`) holds: this module only does `std::path`
//! arithmetic, and the `cfg!` check in [`PlatformKind::current`] is a
//! compile-time constant, not an environment read.
//!
//! FAIL CLOSED (orchestrator ruling): `whisper-base`/`ggml-base.bin` and
//! `whisper-small`/`ggml-small.bin` are PLACEHOLDER labels for the future
//! GGML manifest re-pin — this table is the single place to update then. A
//! store populated only by today's Python CT2 artifacts
//! (`faster-whisper-*`/`model.bin`) never matches these names, so lookups
//! find nothing and the engine raises `ModelNotDownloaded` instead of
//! half-working. Nothing here reads `assets/models_manifest.json`.

use std::path::{Path, PathBuf};

/// One tier binding: the placeholder GGML model id and the artifact filename
/// that must already exist inside the store directory (devops layout
/// `models/<id>/<manifest_version>/<file>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// Store subdirectory / manifest id (`whisper-base`, `whisper-small`).
    pub model_id: &'static str,
    /// GGML artifact looked for inside that directory — never `model.bin`
    /// (a CT2 artifact cannot load in whisper.cpp, so it must not match).
    pub model_file: &'static str,
}

/// The base tier (A6 s3a `fast` + the conservative `auto` fallback).
const BASE_SPEC: ModelSpec = ModelSpec {
    model_id: "whisper-base",
    model_file: "ggml-base.bin",
};

/// The small tier (A6 s3a `standard` + the capable `auto` upgrade). The
/// parity pin `MODEL_IDS["auto"] == MODEL_IDS["standard"]` holds by sharing
/// this ONE spec.
const SMALL_SPEC: ModelSpec = ModelSpec {
    model_id: "whisper-small",
    model_file: "ggml-small.bin",
};

/// `model_size` → tier spec (Python `resolve_model_id`): `fast`→base,
/// `standard`→small, ANY other value (incl. garbage) takes the `auto` path —
/// small ONLY when the capability probe says the machine keeps up (D12:
/// probe, never ISA folklore — conservative base otherwise). `fast` and
/// `standard` are table lookups: they NEVER consult `capable`.
pub fn resolve_spec(model_size: &str, capable: bool) -> ModelSpec {
    match model_size {
        "fast" => BASE_SPEC,
        "standard" => SMALL_SPEC,
        _ => {
            if capable {
                SMALL_SPEC
            } else {
                BASE_SPEC
            }
        }
    }
}

/// [`resolve_spec`] restricted to the id — the exact seam Python's
/// `resolve_model_id` exposes. The engine resolves the whole spec instead
/// (it also needs `model_file` to probe the store); this function exists so
/// the id mapping stays independently testable.
pub fn resolve_model_id(model_size: &str, capable: bool) -> &'static str {
    resolve_spec(model_size, capable).model_id
}

/// Host family for store-path math, injected so BOTH branches are testable
/// on any host (Python `os.name == "nt"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformKind {
    Windows,
    Unix,
}

impl PlatformKind {
    /// The compiled host's family — a `cfg!` constant, NOT an environment
    /// read (the wl-domain deny list stays intact). Both store branches are
    /// still chosen by the caller-supplied value, never by this function.
    pub fn current() -> Self {
        if cfg!(windows) {
            PlatformKind::Windows
        } else {
            PlatformKind::Unix
        }
    }
}

/// Environment snapshot for [`default_store_dir`] (devops s3): taken by the
/// APPLICATION layer (env reads live in wl-app) and passed in, so the domain
/// stays pure. `None` (or an empty value — Python's `or` fallback) selects
/// the platform's home-derived default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreDirEnv {
    /// Windows: `%LOCALAPPDATA%`.
    pub local_app_data: Option<String>,
    /// Unix: `$XDG_DATA_HOME`.
    pub xdg_data_home: Option<String>,
    /// `$HOME` / `%USERPROFILE%` (the application picks the platform's
    /// primary variable before snapshotting).
    pub home: Option<String>,
}

/// Platform model-store root (devops s3): a configured value (trimmed,
/// non-blank) wins VERBATIM — it already names the full root; otherwise
/// `<local_app_data> | <home>\AppData\Local` (Windows) or
/// `<xdg_data_home> | <home>/.local/share` (Unix), then `WhisperLive/models`
/// (the DATA directory, never the config directory) — Python
/// `default_store_dir`. Total: no input can fail and nothing is read.
pub fn default_store_dir(configured: &str, platform: PlatformKind, env: &StoreDirEnv) -> PathBuf {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return PathBuf::from(trimmed);
    }
    let base = match platform {
        PlatformKind::Windows => present(&env.local_app_data).map_or_else(
            || home_base(&env.home).join("AppData").join("Local"),
            PathBuf::from,
        ),
        PlatformKind::Unix => present(&env.xdg_data_home).map_or_else(
            || home_base(&env.home).join(".local").join("share"),
            PathBuf::from,
        ),
    };
    base.join("WhisperLive").join("models")
}

/// Python `os.environ.get(name) or fallback`: an EMPTY value is absent (no
/// trim — a whitespace-only env value is truthy in Python and stays verbatim
/// here, so the two languages resolve identically).
fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|raw| !raw.is_empty())
}

/// Python `os.path.expanduser("~")` — when neither home variable resolves,
/// `expanduser` returns the path UNCHANGED, so the literal `~` survives
/// into the result exactly as it does in Python.
fn home_base(home: &Option<String>) -> PathBuf {
    present(home).map_or_else(|| PathBuf::from("~"), PathBuf::from)
}

/// Python `find_model_dir`'s candidate order: subdir names sorted ascending
/// then REVERSED — lexicographic, NOT numeric (the pin: `["1","10","2"]`
/// yields `2,10,1`), each mapped to `parent/name`. UTF-8 byte order equals
/// code-point order, so Rust's sort matches Python's `sorted()` exactly.
/// Pure by construction: the names arrive as arguments and any filesystem
/// (if there is one) belongs to the caller.
pub fn order_version_dirs(parent: &Path, mut subdir_names: Vec<String>) -> Vec<PathBuf> {
    subdir_names.sort();
    subdir_names.reverse();
    subdir_names
        .into_iter()
        .map(|name| parent.join(name))
        .collect()
}
