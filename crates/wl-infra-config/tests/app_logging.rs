//! Phase 22 — `app_logging` sanitization, rotation, redaction, and production
//! directory guard tests (`wl-infra-config`, QA-owned).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use wl_app::StoreError;
use wl_infra_config::{
    production_config_directory, sanitize_basename, sanitize_log_line, RotatingFileLogger,
    LOG_BACKUP_COUNT, LOG_FILE_NAME, MAX_LOG_BYTES,
};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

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
            "wl-qa-app-logging-{}-{label}-{nanos:x}-{counter:x}",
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

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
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

#[test]
fn sanitize_basename_strips_unix_and_windows_dirs_and_handles_edge_inputs() {
    assert_eq!(
        sanitize_basename("/home/alice/.config/WhisperLive/config.json"),
        "config.json"
    );
    assert_eq!(
        sanitize_basename(r"C:\Users\alice\AppData\Local\WhisperLive\whisperlive.log"),
        "whisperlive.log"
    );
    assert_eq!(sanitize_basename(r"C:\Users\alice\logs\"), "logs");
    assert_eq!(sanitize_basename(""), "<file>");
    assert_eq!(sanitize_basename("   "), "<file>");
    assert_eq!(sanitize_basename("."), "<file>");
    assert_eq!(sanitize_basename(".."), "<file>");
    assert_eq!(sanitize_basename("/tmp/.."), "<file>");
    assert_eq!(sanitize_basename("foo\r\nbar.log"), "foo  bar.log");
}

#[test]
fn sanitize_log_line_blocks_control_character_injection_and_bounds_length() {
    let cleaned = sanitize_log_line("  hello\r\n[ERROR] forged\0tail\x1b[31m  ");
    assert!(!cleaned.contains('\r'));
    assert!(!cleaned.contains('\n'));
    assert!(!cleaned.contains('\0'));
    assert!(!cleaned.contains('\x1b'));
    assert_eq!(cleaned, "hello  [ERROR] forged tail [31m");

    let huge = "a".repeat(5000);
    assert!(sanitize_log_line(&huge).len() <= 2048);
}

#[test]
fn rotating_file_logger_rotates_at_max_bytes_and_prunes_oldest_backup() {
    let _env_guard = lock_env();
    let sandbox = TempDir::new("rotate");
    let redirect_root = sandbox.path.join("appdata_redirect");
    let _g1 = EnvGuard::redirect("LOCALAPPDATA", &redirect_root);
    let _g2 = EnvGuard::redirect("XDG_CONFIG_HOME", &redirect_root);

    let log_dir = sandbox.path.join("logs");
    let logger = RotatingFileLogger::new(&log_dir, 80, 3);
    assert_eq!(logger.log_path(), log_dir.join(LOG_FILE_NAME));
    assert_eq!(MAX_LOG_BYTES, 1_048_576);
    assert_eq!(LOG_BACKUP_COUNT, 3);

    // Each "[INFO] gen-N-000...\n" line is 52 bytes (> 40, <= 80), so every
    // write after the first triggers one rotation step.
    for i in 0..5_usize {
        let msg = format!("gen-{i}-{}", "x".repeat(39));
        logger
            .log("INFO", &msg)
            .expect("temp dir log write succeeds");
    }

    assert_eq!(
        fs::read_to_string(log_dir.join("whisperlive.log"))
            .expect("active log")
            .trim(),
        format!("[INFO] gen-4-{}", "x".repeat(39))
    );
    assert_eq!(
        fs::read_to_string(log_dir.join("whisperlive.log.1"))
            .expect("backup 1")
            .trim(),
        format!("[INFO] gen-3-{}", "x".repeat(39))
    );
    assert_eq!(
        fs::read_to_string(log_dir.join("whisperlive.log.2"))
            .expect("backup 2")
            .trim(),
        format!("[INFO] gen-2-{}", "x".repeat(39))
    );
    assert_eq!(
        fs::read_to_string(log_dir.join("whisperlive.log.3"))
            .expect("backup 3")
            .trim(),
        format!("[INFO] gen-1-{}", "x".repeat(39))
    );
    assert!(
        !log_dir.join("whisperlive.log.4").exists(),
        "oldest backup beyond backup_count must not exist"
    );

    // Sanitized writes keep one line even when inputs carry CR/LF/NUL.
    let single_line_dir = sandbox.path.join("sanitized");
    let single = RotatingFileLogger::with_defaults(&single_line_dir);
    single
        .log("INFO\r\nFAKE", "first\n[ERROR] injected\0tail")
        .expect("sanitized log write succeeds");
    let written = fs::read_to_string(single.log_path()).expect("written log readable");
    assert_eq!(written, "[INFO  FAKE] first [ERROR] injected tail\n");
    assert_eq!(written.lines().count(), 1);
}

#[test]
fn production_guard_forbids_prod_root_and_logs_descendants_and_redacts_debug() {
    let _env_guard = lock_env();
    let sandbox = TempDir::new("prod-guard");
    let secret_log_dir = sandbox.path.join("secret-user-path").join("logs");
    let logger_for_debug = RotatingFileLogger::with_defaults(&secret_log_dir);
    let dbg = format!("{logger_for_debug:?}");
    assert!(dbg.contains("RotatingFileLogger"));
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("secret-user-path"));
    assert!(!dbg.contains("wl-qa-app-logging"));

    let redirect_root = sandbox.path.join("appdata");
    {
        let _g1 = EnvGuard::redirect("LOCALAPPDATA", &redirect_root);
        let _g2 = EnvGuard::redirect("XDG_CONFIG_HOME", &redirect_root);
        let prod = production_config_directory().expect("production dir resolves under redirect");
        assert_eq!(prod, redirect_root.join("WhisperLive"));

        assert_eq!(
            RotatingFileLogger::with_defaults(&prod).log("INFO", "blocked"),
            Err(StoreError::ProductionWriteForbidden)
        );
        assert_eq!(
            RotatingFileLogger::with_defaults(prod.join("logs")).log("INFO", "blocked"),
            Err(StoreError::ProductionWriteForbidden)
        );
        assert_eq!(
            RotatingFileLogger::with_defaults(prod.join("logs").join("nested"))
                .log("INFO", "blocked"),
            Err(StoreError::ProductionWriteForbidden)
        );

        let trailing = PathBuf::from(format!("{}/logs/", prod.display()));
        assert_eq!(
            RotatingFileLogger::with_defaults(trailing).log("INFO", "blocked"),
            Err(StoreError::ProductionWriteForbidden)
        );

        #[cfg(windows)]
        {
            let upper = PathBuf::from(prod.join("logs").to_string_lossy().to_uppercase());
            assert_eq!(
                RotatingFileLogger::with_defaults(upper).log("INFO", "blocked"),
                Err(StoreError::ProductionWriteForbidden)
            );
        }

        assert!(
            !redirect_root.exists(),
            "production guard must fail closed before creating any directory or file"
        );

        // Positive control: unrelated temp dir stays writable.
        let allowed = sandbox.path.join("allowed_logs");
        RotatingFileLogger::with_defaults(&allowed)
            .log("INFO", "allowed")
            .expect("non-production temp dir remains writable");
        assert!(allowed.join(LOG_FILE_NAME).is_file());
    }

    // Deny-by-default when production directory cannot be resolved from env.
    {
        let _u1 = EnvGuard::remove("LOCALAPPDATA");
        let _u2 = EnvGuard::remove("USERPROFILE");
        let _u3 = EnvGuard::remove("XDG_CONFIG_HOME");
        let _u4 = EnvGuard::remove("HOME");
        let unresolvable_target = sandbox.path.join("should_not_create");
        assert_eq!(
            RotatingFileLogger::with_defaults(&unresolvable_target).log("INFO", "blocked"),
            Err(StoreError::DirectoryUnavailable)
        );
        assert!(!unresolvable_target.exists());
    }
}
