//! Phase 3 — binding C1 proof: `SaveConfig` and BOTH store write entry points
//! reject the resolved production config directory before creating any temp
//! file or directory.
//!
//! The rejection test retargets the platform's production config root
//! (`LOCALAPPDATA` on Windows, `XDG_CONFIG_HOME` on POSIX) to a disposable
//! temp directory for its duration: `production_config_directory()` is
//! resolved on every call (paths.rs contract: "env may change under tests"),
//! so the guard is exercised against *the resolved production directory of
//! the call* while a guard regression can NEVER touch the operator's real
//! config. A read-only assertion additionally pins the ambient resolution
//! shape.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::{
    ConfigStorePort, DiscardNotices, LoadConfig, ProtectError, SaveConfig, SaveError,
    SecretProtectorPort, StoreError, UnprotectError,
};
use wl_domain::{SecretEnvelope, SecretString};
use wl_infra_config::{production_config_directory, ConfigStore};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wl-qa-guard-{}-{label}-{nanos:x}-{counter:x}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Restores the redirected variable even when an assertion unwinds.
struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn redirect(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var(key).ok();
        let text = value.to_str().expect("redirect path must be UTF-8");
        std::env::set_var(key, text);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(previous) => std::env::set_var(self.key, previous),
            None => std::env::remove_var(self.key),
        }
    }
}

struct MockProtector;

impl SecretProtectorPort for MockProtector {
    fn protect(&self, plaintext: &SecretString) -> Result<SecretEnvelope, ProtectError> {
        Ok(SecretEnvelope::new(format!(
            "mock:{}",
            plaintext.expose().len()
        )))
    }

    fn unprotect(&self, envelope: &SecretEnvelope) -> Result<SecretString, UnprotectError> {
        if envelope.raw().starts_with("mock:") {
            Ok(SecretString::new("decoded"))
        } else {
            Err(UnprotectError::UnsupportedEnvelope)
        }
    }
}

#[test]
fn save_config_rejects_the_resolved_production_directory() {
    // 1. Ambient resolution shape (read-only): production dir is the
    //    `WhisperLive` subdir of the platform config root — parity with
    //    `config_manager._config_directory`.
    if let Ok(existing) = std::env::var("LOCALAPPDATA") {
        if !existing.is_empty() {
            let expected = PathBuf::from(&existing).join("WhisperLive");
            assert_eq!(
                production_config_directory().as_deref(),
                Some(expected.as_path()),
                "production resolution must follow %LOCALAPPDATA%\\WhisperLive"
            );
        }
    }

    // 2. Retarget production resolution to a disposable directory: redirect
    //    the variable `production_config_directory()` consults on THIS
    //    platform — `LOCALAPPDATA` on Windows, `XDG_CONFIG_HOME` on POSIX
    //    (which takes precedence over the `$HOME/.config` fallback).
    let sandbox = TempDir::new("production-redirect");
    let redirect_root = sandbox.path.join("appdata");
    let redirect_key = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "XDG_CONFIG_HOME"
    };
    let _env = EnvGuard::redirect(redirect_key, &redirect_root);
    let resolved = production_config_directory().expect("production dir resolves under redirect");
    assert_eq!(resolved, redirect_root.join("WhisperLive"));
    assert!(
        !resolved.exists(),
        "the resolved production dir must not exist yet"
    );

    // 3. Store-level denial: both write entry points refuse BEFORE creating
    //    any directory, reservation, or temp file.
    let production_store = ConfigStore::for_directory(&resolved);
    assert_eq!(
        production_store.write_atomic(b"{\"x\": 1}\n"),
        Err(StoreError::ProductionWriteForbidden),
        "write_atomic must refuse the production directory"
    );
    assert_eq!(
        production_store.write_atomic_no_overwrite(b"{\"x\": 1}\n"),
        Err(StoreError::ProductionWriteForbidden),
        "write_atomic_no_overwrite must refuse the production directory"
    );
    assert!(
        !resolved.exists(),
        "refusal must happen before create_dir_all"
    );
    assert!(!resolved.join("config.json").exists());

    // Guard-bypass attempts: trailing separator and (on Windows) case
    // folding must not slip past the equality check.
    let trailing = ConfigStore::for_directory(format!("{}\\", resolved.display()));
    assert_eq!(
        trailing.write_atomic(b"x"),
        Err(StoreError::ProductionWriteForbidden),
        "trailing-separator alias of the production dir must be refused"
    );
    #[cfg(windows)]
    {
        let upper = ConfigStore::for_directory(resolved.to_string_lossy().to_uppercase());
        assert_eq!(
            upper.write_atomic(b"x"),
            Err(StoreError::ProductionWriteForbidden),
            "case-folded alias of the production dir must be refused"
        );
    }
    assert!(!resolved.exists());

    // 4. SaveConfig-level denial (the ASSERT): a fully loaded config handed to
    //    SaveConfig bound to the production directory fails typed, with no
    //    artifact left behind.
    let source_store = ConfigStore::for_directory(sandbox.path.join("source"));
    let protector = MockProtector;
    let loaded = LoadConfig::new(&source_store, &protector, &DiscardNotices).run();
    let result = SaveConfig::new(&production_store, &protector).run(&loaded);
    assert_eq!(
        result,
        Err(SaveError::ProductionWriteForbidden),
        "SaveConfig must reject the resolved production config directory"
    );
    assert!(
        !resolved.exists(),
        "SaveConfig refusal must create no temp file or directory"
    );
    assert!(
        !sandbox.path.join("appdata").exists(),
        "no directory may be created at all"
    );

    // 5. Positive control: while production is redirected, an unrelated temp
    //    directory stays writable — the guard denies exactly production, not
    //    everything.
    let allowed_dir = sandbox.path.join("allowed");
    let allowed_store = ConfigStore::for_directory(&allowed_dir);
    allowed_store
        .write_atomic(b"{\"ok\": true}\n")
        .expect("a non-production temp dir must remain writable");
    let written = fs::read(allowed_dir.join("config.json")).expect("positive control file");
    assert!(!written.is_empty());

    // `_env` drops here and restores the ambient platform redirect variable.
}
